//! Direct Vulkan descriptor set layouts, chunked `DescriptorArena`, validated `VulkanBindGroup`,
//! `VulkanPipelineLayout`, and `VulkanSampler`.
//!
//! Enforces strict binding validation (P0-4), cross-device `Arc::ptr_eq` checks (P0-5),
//! `descriptor_binding_partially_bound` gating (P1-9), error-path RAII cleanup (P1-10), and
//! cycle-free `RetainedObject` retirement (P1-4).

use core::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use super::vk_ffi as vk;

use super::{VulkanError, check_same_device, lock_unpoison};
use super::device::{VulkanDeviceShared, VulkanTexture, VulkanTextureInner};
use super::readback::VulkanBuffer;
use super::sync::RetainedObject;
use crate::types::{
    BindGroupLayoutEntry, BindingType, BufferBindingType, Extent3d, Label, SamplerDescriptor,
    TextureFormat, TextureUsages,
};

const MAX_SETS_PER_CHUNK: u32 = 256;

/// Concrete `VkDescriptorSetLayout` wrapper.
pub struct VulkanBindGroupLayout {
    pub(crate) shared: Arc<VulkanDeviceShared>,
    pub(crate) raw: vk::DescriptorSetLayout,
    pub(crate) entries: Vec<BindGroupLayoutEntry>,
    pub(crate) dynamic_offset_count: u32,
    /// Maps each `BindingType::ExternalTexture` declared binding index to its companion
    /// 208-byte `ExternalTextureParams` `UNIFORM_BUFFER` binding index.
    pub(crate) external_params_bindings: Vec<(u32, u32)>,
}

impl VulkanBindGroupLayout {
    pub(crate) fn new(
        shared: &Arc<VulkanDeviceShared>,
        entries: &[BindGroupLayoutEntry],
    ) -> Result<Self, VulkanError> {
        let mut vk_bindings = Vec::with_capacity(entries.len());
        let mut binding_flags = Vec::with_capacity(entries.len());
        let mut external_params_bindings = Vec::new();
        let mut needs_indexing_flags = false;
        let mut dynamic_offset_count = 0u32;
        let mut next_synthetic_binding = entries
            .iter()
            .map(|e| e.binding)
            .max()
            .map_or(0, |m| m.saturating_add(1));

        for entry in entries {
            let stages = super::shader_stages_to_vk(entry.visibility);
            if matches!(entry.ty, BindingType::ExternalTexture) {
                // Multi-plane external texture: 3 SAMPLED_IMAGE descriptors at entry.binding +
                // companion 208-byte ExternalTextureParams UNIFORM_BUFFER at a non-colliding slot.
                vk_bindings.push(vk::DescriptorSetLayoutBinding { binding: entry.binding, descriptor_type: vk::DescriptorType::SAMPLED_IMAGE, descriptor_count: 3, stage_flags: stages, ..Default::default() });
                binding_flags.push(vk::DescriptorBindingFlags::empty());

                let params_binding = next_synthetic_binding;
                next_synthetic_binding = next_synthetic_binding.saturating_add(1);
                external_params_bindings.push((entry.binding, params_binding));
                vk_bindings.push(vk::DescriptorSetLayoutBinding { binding: params_binding, descriptor_type: vk::DescriptorType::UNIFORM_BUFFER, descriptor_count: 1, stage_flags: stages, ..Default::default() });
                binding_flags.push(vk::DescriptorBindingFlags::empty());
                continue;
            }
            let (desc_type, is_dynamic) = binding_type_to_vk(&entry.ty);
            if is_dynamic { dynamic_offset_count += 1; }
            let count = entry.count.map_or(1, |c| c.get());
            vk_bindings.push(vk::DescriptorSetLayoutBinding { binding: entry.binding, descriptor_type: desc_type, descriptor_count: count, stage_flags: stages, ..Default::default() });
            // P1-9: gate `PARTIALLY_BOUND` strictly on `descriptor_binding_partially_bound`.
            let flag = if entry.count.is_some() && shared.has_descriptor_binding_partially_bound {
                needs_indexing_flags = true;
                vk::DescriptorBindingFlags::PARTIALLY_BOUND
            } else {
                vk::DescriptorBindingFlags::empty()
            };
            binding_flags.push(flag);
        }

        let mut flags_info = vk::DescriptorSetLayoutBindingFlagsCreateInfo { binding_count: binding_flags.len() as u32, p_binding_flags: binding_flags.as_ptr(), ..Default::default() };
        let mut create_info = vk::DescriptorSetLayoutCreateInfo { binding_count: vk_bindings.len() as u32, p_bindings: vk_bindings.as_ptr(), ..Default::default() };
        if needs_indexing_flags {
            // SAFETY: both structs have Vulkan headers and stay live across `vkCreateDescriptorSetLayout`.
            unsafe { vk::push_next(&mut create_info, &mut flags_info) };
        }

        // SAFETY: `create_info` and optional `flags_info` reference live slices on `shared.raw`.
        let raw = unsafe { shared.raw.create_descriptor_set_layout(&create_info) }
            .map_err(|e| VulkanError::from_vk("vkCreateDescriptorSetLayout", e))?;

        Ok(Self {
            shared: Arc::clone(shared),
            raw,
            entries: entries.to_vec(),
            dynamic_offset_count,
            external_params_bindings,
        })
    }

    #[must_use] pub const fn raw(&self) -> vk::DescriptorSetLayout { self.raw }
    #[must_use] pub const fn dynamic_offset_count(&self) -> u32 { self.dynamic_offset_count }

    #[must_use]
    pub(crate) fn is_compatible_with(&self, other: &Self) -> bool {
        if !Arc::ptr_eq(&self.shared, &other.shared) {
            return false;
        }
        if self.raw == other.raw {
            return true;
        }
        self.dynamic_offset_count == other.dynamic_offset_count
            && self.entries.len() == other.entries.len()
            && self.external_params_bindings == other.external_params_bindings
            && (self.entries == other.entries
                || (self.entries.iter().all(|e| other.entries.contains(e))
                    && other.entries.iter().all(|e| self.entries.contains(e))))
    }
}

impl Drop for VulkanBindGroupLayout {
    fn drop(&mut self) {
        // SAFETY: `self.raw` belongs to `self.shared`.
        unsafe { self.shared.raw.destroy_descriptor_set_layout(self.raw) };
    }
}

/// Resource bound to a single slot of a `VulkanBindGroup`.
pub enum VulkanBindResource<'a> {
    Buffer { buffer: &'a VulkanBuffer, offset: u64, size: Option<u64> },
    Sampler(&'a VulkanSampler),
    TextureView(&'a VulkanTextureView),
    TextureViewArray(&'a [&'a VulkanTextureView]),
    ExternalTexture(&'a super::query::VulkanExternalTexture),
}

/// Entry describing one binding in a `VulkanBindGroup`.
pub struct VulkanBindGroupEntry<'a> {
    pub binding: u32,
    pub resource: VulkanBindResource<'a>,
}

struct PoolChunk {
    id: u64,
    raw: vk::DescriptorPool,
    live_sets: u32,
}

struct ArenaState {
    next_id: u64,
    chunks: Vec<PoolChunk>,
}

/// Chunked `VkDescriptorPool` allocator growing on demand and freeing empty non-head chunks
/// outside the mutex.
pub struct DescriptorArena {
    state: Mutex<ArenaState>,
}

impl Default for DescriptorArena {
    fn default() -> Self { Self::new() }
}

impl DescriptorArena {
    #[must_use]
    pub fn new() -> Self {
        Self { state: Mutex::new(ArenaState { next_id: 1, chunks: Vec::new() }) }
    }

    pub(crate) fn allocate(&self, raw: &vk::Device, layout: vk::DescriptorSetLayout) -> Result<(u64, vk::DescriptorSet), VulkanError> {
        let layouts = [layout];
        {
            let mut state = lock_unpoison(&self.state);
            if let Some(chunk) = state.chunks.last_mut() {
                let info = vk::DescriptorSetAllocateInfo { descriptor_pool: chunk.raw, descriptor_set_count: layouts.len() as u32, p_set_layouts: layouts.as_ptr(), ..Default::default() };
                // SAFETY: `chunk.raw` and `layout` are live handles on `raw`, synchronized by mutex.
                match unsafe { raw.allocate_descriptor_sets(&info) } {
                    Ok(mut sets) => {
                        chunk.live_sets += 1;
                        return Ok((chunk.id, sets.pop().unwrap()));
                    }
                    Err(vk::Result::ERROR_OUT_OF_POOL_MEMORY | vk::Result::ERROR_FRAGMENTED_POOL) => {}
                    Err(err) => return Err(VulkanError::from_vk("vkAllocateDescriptorSets", err)),
                }
            }
        }

        let pool_sizes = [
            vk::DescriptorPoolSize { ty: vk::DescriptorType::UNIFORM_BUFFER, descriptor_count: MAX_SETS_PER_CHUNK * 4 },
            vk::DescriptorPoolSize { ty: vk::DescriptorType::UNIFORM_BUFFER_DYNAMIC, descriptor_count: MAX_SETS_PER_CHUNK * 2 },
            vk::DescriptorPoolSize { ty: vk::DescriptorType::STORAGE_BUFFER, descriptor_count: MAX_SETS_PER_CHUNK * 4 },
            vk::DescriptorPoolSize { ty: vk::DescriptorType::STORAGE_BUFFER_DYNAMIC, descriptor_count: MAX_SETS_PER_CHUNK * 2 },
            vk::DescriptorPoolSize { ty: vk::DescriptorType::SAMPLER, descriptor_count: MAX_SETS_PER_CHUNK * 4 },
            vk::DescriptorPoolSize { ty: vk::DescriptorType::SAMPLED_IMAGE, descriptor_count: MAX_SETS_PER_CHUNK * 8 },
            vk::DescriptorPoolSize { ty: vk::DescriptorType::STORAGE_IMAGE, descriptor_count: MAX_SETS_PER_CHUNK * 4 },
        ];
        let pool_info = vk::DescriptorPoolCreateInfo { flags: vk::DescriptorPoolCreateFlags::FREE_DESCRIPTOR_SET, max_sets: MAX_SETS_PER_CHUNK, pool_size_count: pool_sizes.len() as u32, p_pool_sizes: pool_sizes.as_ptr(), ..Default::default() };
        // SAFETY: `pool_info` has positive `max_sets` and valid `pool_sizes`.
        let pool = unsafe { raw.create_descriptor_pool(&pool_info) }
            .map_err(|e| VulkanError::from_vk("vkCreateDescriptorPool", e))?;

        let alloc_info = vk::DescriptorSetAllocateInfo { descriptor_pool: pool, descriptor_set_count: layouts.len() as u32, p_set_layouts: layouts.as_ptr(), ..Default::default() };
        // SAFETY: `pool` was freshly created exclusively by this call.
        let mut sets = match unsafe { raw.allocate_descriptor_sets(&alloc_info) } {
            Ok(sets) => sets,
            Err(err) => {
                // SAFETY: `pool` has zero allocated sets; destroy on failure.
                unsafe { raw.destroy_descriptor_pool(pool) };
                return Err(VulkanError::from_vk("vkAllocateDescriptorSets(fresh)", err));
            }
        };
        let set = sets.pop().unwrap();

        let mut state = lock_unpoison(&self.state);
        let id = state.next_id;
        state.next_id += 1;
        state.chunks.push(PoolChunk { id, raw: pool, live_sets: 1 });
        Ok((id, set))
    }

    pub(crate) fn free(&self, raw: &vk::Device, pool_id: u64, set: vk::DescriptorSet) {
        let retired_pool: Option<vk::DescriptorPool> = {
            let mut state = lock_unpoison(&self.state);
            let last_idx = state.chunks.len().saturating_sub(1);
            let mut dead = None;
            if let Some(pos) = state.chunks.iter().position(|c| c.id == pool_id) {
                let pool_raw = state.chunks[pos].raw;
                // SAFETY: `set` was allocated from `pool_raw` with `FREE_DESCRIPTOR_SET` and is idle.
                unsafe { raw.free_descriptor_sets(pool_raw, &[set]) }.ok();
                state.chunks[pos].live_sets = state.chunks[pos].live_sets.saturating_sub(1);
                if state.chunks[pos].live_sets == 0 && pos != last_idx {
                    dead = Some(state.chunks.remove(pos).raw);
                }
            }
            dead
        };
        if let Some(pool) = retired_pool {
            // SAFETY: `pool` has zero live sets and has been removed from `chunks`.
            unsafe { raw.destroy_descriptor_pool(pool) };
        }
    }

    pub(crate) fn destroy_all(&self, raw: &vk::Device) {
        let pools: Vec<vk::DescriptorPool> = lock_unpoison(&self.state).chunks.drain(..).map(|c| c.raw).collect();
        for pool in pools {
            // SAFETY: device is shutting down after idle wait.
            unsafe { raw.destroy_descriptor_pool(pool) };
        }
    }

    #[must_use]
    pub fn live_chunk_count(&self) -> usize { lock_unpoison(&self.state).chunks.len() }
}

/// RAII cleanup guard freeing a freshly allocated descriptor set on early `?` error (P1-10).
struct AllocSetGuard<'a> {
    shared: &'a VulkanDeviceShared,
    pool_id: u64,
    set: vk::DescriptorSet,
    armed: bool,
}

impl AllocSetGuard<'_> {
    fn disarm(mut self) -> (u64, vk::DescriptorSet) {
        self.armed = false;
        (self.pool_id, self.set)
    }
}

impl Drop for AllocSetGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.shared.descriptor_arena.free(&self.shared.raw, self.pool_id, self.set);
        }
    }
}

pub(crate) struct VulkanBindGroupInner {
    pub(crate) shared: Arc<VulkanDeviceShared>,
    pub(crate) raw: vk::DescriptorSet,
    pool_id: u64,
    pub(crate) layout: Arc<VulkanBindGroupLayout>,
    pub(crate) bound_buffers: Vec<VulkanBuffer>,
    pub(crate) bound_views: Vec<VulkanTextureView>,
    pub(crate) bound_view_layouts: Vec<(VulkanTextureView, vk::ImageLayout)>,
    pub(crate) bound_samplers: Vec<VulkanSampler>,
    pub(crate) dynamic_bindings: Vec<super::pass_state::DynamicBufferBinding>,
    pub(crate) last_used_serial: AtomicU64,
    _live: super::query::VkLive,
}

impl VulkanBindGroupInner {
    pub(crate) fn mark_used(&self, serial: u64) {
        self.last_used_serial.fetch_max(serial, Ordering::AcqRel);
        for b in &self.bound_buffers { b.inner.mark_used(serial); }
        for v in &self.bound_views { v.inner.mark_used(serial); }
        for s in &self.bound_samplers { s.inner.mark_used(serial); }
    }
}

impl Drop for VulkanBindGroupInner {
    fn drop(&mut self) {
        let used = self.last_used_serial.load(Ordering::Acquire);
        self.shared.sync.retire_at(
            &self.shared,
            used,
            RetainedObject::DescriptorSet { pool_id: self.pool_id, set: self.raw },
        );
    }
}

/// Concrete `VkDescriptorSet` handle retaining its layout and all bound GPU resources.
#[derive(Clone)]
pub struct VulkanBindGroup {
    pub(crate) inner: Arc<VulkanBindGroupInner>,
}

impl VulkanBindGroup {
    pub(crate) fn new(
        shared: &Arc<VulkanDeviceShared>,
        layout: &Arc<VulkanBindGroupLayout>,
        entries: &[VulkanBindGroupEntry<'_>],
    ) -> Result<Self, VulkanError> {
        check_same_device(shared, &layout.shared)?;
        if entries.len() != layout.entries.len() {
            return Err(VulkanError::InvalidArgument("bind group entry count does not match layout"));
        }

        let mut buf_infos: Vec<vk::DescriptorBufferInfo> = Vec::new();
        let mut img_infos: Vec<vk::DescriptorImageInfo> = Vec::new();
        let mut write_specs: Vec<(u32, vk::DescriptorType, usize, usize, bool)> = Vec::with_capacity(entries.len());
        let mut seen_bindings: Vec<u32> = Vec::with_capacity(entries.len());
        let mut bound_buffers: Vec<VulkanBuffer> = Vec::new();
        let mut bound_views: Vec<VulkanTextureView> = Vec::new();
        let mut bound_view_layouts: Vec<(VulkanTextureView, vk::ImageLayout)> = Vec::new();
        let mut bound_samplers: Vec<VulkanSampler> = Vec::new();
        let mut dynamic_bindings: Vec<super::pass_state::DynamicBufferBinding> = Vec::new();

        // Validate every binding's variant, array count, range bounds, and device identity BEFORE
        // allocating a descriptor set or issuing `vkUpdateDescriptorSets` (P0-4, P0-5).
        for entry in entries {
            if seen_bindings.contains(&entry.binding) {
                return Err(VulkanError::InvalidArgument("duplicate bind group entry binding"));
            }
            seen_bindings.push(entry.binding);
            let layout_entry = layout
                .entries
                .iter()
                .find(|e| e.binding == entry.binding)
                .ok_or(VulkanError::InvalidArgument("bind group entry binding not in layout"))?;
            let (desc_type, _) = binding_type_to_vk(&layout_entry.ty);

            match (&layout_entry.ty, &entry.resource) {
                (
                    BindingType::Buffer { ty, has_dynamic_offset, .. },
                    VulkanBindResource::Buffer { buffer, offset, size },
                ) => {
                    check_same_device(shared, &buffer.inner.shared)?;
                    if layout_entry.count.is_some() {
                        return Err(VulkanError::InvalidArgument("buffer binding arrays are unsupported"));
                    }
                    let is_storage = matches!(ty, BufferBindingType::Storage { .. });
                    let min_align = u64::from(if is_storage {
                        shared.limits.min_storage_buffer_offset_alignment
                    } else {
                        shared.limits.min_uniform_buffer_offset_alignment
                    })
                    .max(1);
                    if !offset.is_multiple_of(min_align) {
                        return Err(VulkanError::InvalidArgument("buffer binding offset is not aligned"));
                    }
                    if *offset >= buffer.size() {
                        return Err(VulkanError::InvalidArgument("buffer binding offset out of bounds"));
                    }
                    let range = match *size {
                        Some(sz) => {
                            if sz == 0 || offset.checked_add(sz).is_none_or(|end| end > buffer.size()) {
                                return Err(VulkanError::InvalidArgument("buffer binding size out of bounds"));
                            }
                            sz
                        }
                        None => buffer.size() - *offset,
                    };
                    if *has_dynamic_offset {
                        dynamic_bindings.push(super::pass_state::DynamicBufferBinding {
                            binding: entry.binding,
                            is_storage,
                            base_offset: *offset,
                            bound_size: range,
                            buffer_size: buffer.size(),
                        });
                    }
                    let start = buf_infos.len();
                    buf_infos.push(vk::DescriptorBufferInfo { buffer: buffer.raw(), offset: *offset, range });
                    write_specs.push((entry.binding, desc_type, start, 1, true));
                    bound_buffers.push((*buffer).clone());
                }
                (BindingType::Sampler(_), VulkanBindResource::Sampler(sampler)) => {
                    check_same_device(shared, &sampler.inner.shared)?;
                    if layout_entry.count.is_some() {
                        return Err(VulkanError::InvalidArgument("sampler binding arrays are unsupported"));
                    }
                    let start = img_infos.len();
                    img_infos.push(vk::DescriptorImageInfo {
                        sampler: sampler.raw(),
                        image_view: vk::ImageView::null(),
                        image_layout: vk::ImageLayout::UNDEFINED,
                    });
                    write_specs.push((entry.binding, desc_type, start, 1, false));
                    bound_samplers.push((*sampler).clone());
                }
                (
                    BindingType::Texture { .. } | BindingType::ExternalTexture | BindingType::StorageTexture { .. },
                    VulkanBindResource::TextureView(view),
                ) => {
                    check_same_device(shared, &view.inner.shared)?;
                    if layout_entry.count.is_some() {
                        return Err(VulkanError::InvalidArgument("expected TextureViewArray for binding array"));
                    }
                    let start = img_infos.len();
                    let (req_usage, image_layout) = if desc_type == vk::DescriptorType::STORAGE_IMAGE {
                        (TextureUsages::STORAGE_BINDING, vk::ImageLayout::GENERAL)
                    } else {
                        (TextureUsages::TEXTURE_BINDING, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                    };
                    if !view.usage().contains(req_usage) {
                        return Err(VulkanError::InvalidArgument("texture view lacks required binding usage"));
                    }
                    img_infos.push(vk::DescriptorImageInfo {
                        sampler: vk::Sampler::null(),
                        image_view: view.raw(),
                        image_layout,
                    });
                    write_specs.push((entry.binding, desc_type, start, 1, false));
                    bound_views.push((*view).clone());
                    bound_view_layouts.push(((*view).clone(), image_layout));
                }
                (
                    BindingType::Texture { .. } | BindingType::ExternalTexture | BindingType::StorageTexture { .. },
                    VulkanBindResource::TextureViewArray(views),
                ) => {
                    let Some(expected) = layout_entry.count else {
                        return Err(VulkanError::InvalidArgument("TextureViewArray supplied for non-array binding"));
                    };
                    let expected_len = expected.get() as usize;
                    if views.len() > expected_len
                        || (!shared.has_descriptor_binding_partially_bound && views.len() != expected_len)
                    {
                        return Err(VulkanError::InvalidArgument("texture view array length mismatch"));
                    }
                    let start = img_infos.len();
                    let (req_usage, image_layout) = if desc_type == vk::DescriptorType::STORAGE_IMAGE {
                        (TextureUsages::STORAGE_BINDING, vk::ImageLayout::GENERAL)
                    } else {
                        (TextureUsages::TEXTURE_BINDING, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                    };
                    for view in *views {
                        check_same_device(shared, &view.inner.shared)?;
                        if !view.usage().contains(req_usage) {
                            return Err(VulkanError::InvalidArgument("texture view lacks required binding usage"));
                        }
                        img_infos.push(vk::DescriptorImageInfo {
                            sampler: vk::Sampler::null(),
                            image_view: view.raw(),
                            image_layout,
                        });
                        bound_views.push((*view).clone());
                        bound_view_layouts.push(((*view).clone(), image_layout));
                    }
                    write_specs.push((entry.binding, desc_type, start, views.len(), false));
                }
                (BindingType::ExternalTexture, VulkanBindResource::ExternalTexture(ext)) => {
                    check_same_device(shared, &ext.shared)?;
                    let img_start = img_infos.len();
                    for plane in ext.planes() {
                        if !plane.usage().contains(TextureUsages::TEXTURE_BINDING) {
                            return Err(VulkanError::InvalidArgument("external texture plane lacks TEXTURE_BINDING usage"));
                        }
                        img_infos.push(vk::DescriptorImageInfo {
                            sampler: vk::Sampler::null(),
                            image_view: plane.raw(),
                            image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                        });
                        bound_views.push(plane.clone());
                        bound_view_layouts.push((plane.clone(), vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL));
                    }
                    write_specs.push((entry.binding, vk::DescriptorType::SAMPLED_IMAGE, img_start, 3, false));
                    if let Some(&(_, params_binding)) = layout
                        .external_params_bindings
                        .iter()
                        .find(|&&(b, _)| b == entry.binding)
                    {
                        let buf_start = buf_infos.len();
                        let pb = ext.params_buffer();
                        buf_infos.push(vk::DescriptorBufferInfo {
                            buffer: pb.raw(),
                            offset: 0,
                            range: pb.size(),
                        });
                        write_specs.push((params_binding, vk::DescriptorType::UNIFORM_BUFFER, buf_start, 1, true));
                        bound_buffers.push(pb.clone());
                    }
                }
                _ => {
                    return Err(VulkanError::InvalidArgument("bind group resource variant does not match layout"));
                }
            }
        }

        let (pool_id, raw) = shared.descriptor_arena.allocate(&shared.raw, layout.raw)?;
        let guard = AllocSetGuard { shared, pool_id, set: raw, armed: true };

        let writes: Vec<vk::WriteDescriptorSet> = write_specs
            .iter()
            .filter(|spec| spec.3 > 0)
            .map(|&(binding, ty, start, count, is_buf)| {
                let mut w = vk::WriteDescriptorSet {
                    dst_set: raw,
                    dst_binding: binding,
                    descriptor_count: count as u32,
                    descriptor_type: ty,
                    ..Default::default()
                };
                if is_buf {
                    w.p_buffer_info = buf_infos[start..start + count].as_ptr();
                } else {
                    w.p_image_info = img_infos[start..start + count].as_ptr();
                }
                w
            })
            .collect();

        if !writes.is_empty() {
            // SAFETY: `raw` is a fresh descriptor set and every slice in `writes` is non-empty and live.
            unsafe { shared.raw.update_descriptor_sets(&writes, &[]) };
        }
        if !dynamic_bindings.is_sorted_by_key(|b| b.binding) {
            let mut order: Vec<(u64, u32)> = dynamic_bindings
                .iter()
                .enumerate()
                .map(|(i, b)| (u64::from(b.binding), i as u32))
                .collect();
            rune_core::sort::sort_u64_u32_pairs(&mut order);
            let prev = core::mem::take(&mut dynamic_bindings);
            dynamic_bindings = order.into_iter().map(|(_, i)| prev[i as usize]).collect();
        }
        let (pool_id, raw) = guard.disarm();

        Ok(Self {
            inner: Arc::new(VulkanBindGroupInner {
                shared: Arc::clone(shared),
                raw,
                pool_id,
                layout: Arc::clone(layout),
                bound_buffers,
                bound_views,
                bound_view_layouts,
                bound_samplers,
                dynamic_bindings,
                last_used_serial: AtomicU64::new(0),
                _live: super::query::VkLive::new(&shared.counters.bind_groups),
            }),
        })
    }

    #[must_use] pub fn raw(&self) -> vk::DescriptorSet { self.inner.raw }
}

/// Concrete `VkPipelineLayout` wrapper.
pub struct VulkanPipelineLayout {
    pub(crate) shared: Arc<VulkanDeviceShared>,
    pub(crate) raw: vk::PipelineLayout,
    push_constant_stages: vk::ShaderStageFlags,
    push_constant_size: u32,
    pub(crate) set_layouts: Vec<Arc<VulkanBindGroupLayout>>,
    pub(crate) push_ranges: Vec<vk::PushConstantRange>,
}

impl VulkanPipelineLayout {
    pub(crate) fn new(
        shared: &Arc<VulkanDeviceShared>,
        bind_group_layouts: &[&Arc<VulkanBindGroupLayout>],
        push_constant_ranges: &[vk::PushConstantRange],
    ) -> Result<Self, VulkanError> {
        for l in bind_group_layouts {
            check_same_device(shared, &l.shared)?;
        }
        for r in push_constant_ranges {
            if !r.offset.is_multiple_of(crate::types::IMMEDIATE_DATA_ALIGNMENT)
                || !r.size.is_multiple_of(crate::types::IMMEDIATE_DATA_ALIGNMENT)
            {
                return Err(VulkanError::InvalidArgument(
                    "push constant range offset and size must be 4-byte aligned",
                ));
            }
            let Some(end) = r.offset.checked_add(r.size) else {
                return Err(VulkanError::InvalidArgument("push constant range overflow"));
            };
            if end > shared.limits.max_immediate_size {
                return Err(VulkanError::InvalidArgument(
                    "push constant range exceeds device max_immediate_size",
                ));
            }
        }
        let set_layouts: Vec<vk::DescriptorSetLayout> = bind_group_layouts.iter().map(|l| l.raw).collect();
        let create_info = vk::PipelineLayoutCreateInfo { set_layout_count: set_layouts.len() as u32, p_set_layouts: set_layouts.as_ptr(), push_constant_range_count: push_constant_ranges.len() as u32, p_push_constant_ranges: push_constant_ranges.as_ptr(), ..Default::default() };
        // SAFETY: all `set_layouts` were verified to belong to `shared.raw`.
        let raw = unsafe { shared.raw.create_pipeline_layout(&create_info) }
            .map_err(|e| VulkanError::from_vk("vkCreatePipelineLayout", e))?;
        let push_constant_stages = push_constant_ranges
            .iter()
            .fold(vk::ShaderStageFlags::empty(), |acc, r| acc | r.stage_flags);
        let push_constant_size = push_constant_ranges
            .iter()
            .map(|r| r.offset.saturating_add(r.size))
            .max()
            .unwrap_or(0);
        Ok(Self {
            shared: Arc::clone(shared),
            raw,
            push_constant_stages,
            push_constant_size,
            set_layouts: bind_group_layouts.iter().map(|l| Arc::clone(l)).collect(),
            push_ranges: push_constant_ranges.to_vec(),
        })
    }

    #[must_use] pub const fn raw(&self) -> vk::PipelineLayout { self.raw }
    #[must_use] pub const fn push_constant_stages(&self) -> vk::ShaderStageFlags { self.push_constant_stages }
    #[must_use] pub const fn push_constant_size(&self) -> u32 { self.push_constant_size }

    #[must_use]
    pub(crate) fn compatible_for_push_constants(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.shared, &other.shared)
            && (self.raw == other.raw || push_ranges_equal(&self.push_ranges, &other.push_ranges))
    }

    #[must_use]
    pub(crate) fn compatible_through(&self, other: &Self, set_index: usize) -> bool {
        if !Arc::ptr_eq(&self.shared, &other.shared) {
            return false;
        }
        if self.raw == other.raw {
            return set_index < self.set_layouts.len();
        }
        if set_index >= self.set_layouts.len() || set_index >= other.set_layouts.len() {
            return false;
        }
        if !push_ranges_equal(&self.push_ranges, &other.push_ranges) {
            return false;
        }
        (0..=set_index).all(|i| self.set_layouts[i].is_compatible_with(&other.set_layouts[i]))
    }
}

fn push_ranges_equal(a: &[vk::PushConstantRange], b: &[vk::PushConstantRange]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.stage_flags == y.stage_flags && x.offset == y.offset && x.size == y.size
        })
}

impl Drop for VulkanPipelineLayout {
    fn drop(&mut self) {
        // SAFETY: `self.raw` belongs to `self.shared`.
        unsafe { self.shared.raw.destroy_pipeline_layout(self.raw) };
    }
}

pub(crate) struct VulkanSamplerInner {
    pub(crate) shared: Arc<VulkanDeviceShared>,
    pub(crate) raw: vk::Sampler,
    pub(crate) last_used_serial: AtomicU64,
}

impl VulkanSamplerInner {
    pub(crate) fn mark_used(&self, serial: u64) {
        self.last_used_serial.fetch_max(serial, Ordering::AcqRel);
    }
}

impl Drop for VulkanSamplerInner {
    fn drop(&mut self) {
        let used = self.last_used_serial.load(Ordering::Acquire);
        self.shared.sync.retire_at(&self.shared, used, RetainedObject::Sampler(self.raw));
    }
}

/// Concrete Vulkan sampler (`VkSampler`).
#[derive(Clone)]
pub struct VulkanSampler {
    pub(crate) inner: Arc<VulkanSamplerInner>,
}

impl VulkanSampler {
    pub(crate) fn new(
        shared: &Arc<VulkanDeviceShared>,
        desc: &SamplerDescriptor<Label<'_>>,
    ) -> Result<Self, VulkanError> {
        let info = vk::SamplerCreateInfo {
            mag_filter: super::filter_to_vk(desc.mag_filter),
            min_filter: super::filter_to_vk(desc.min_filter),
            mipmap_mode: super::mipmap_filter_to_vk(desc.mipmap_filter),
            address_mode_u: super::address_mode_to_vk(desc.address_mode_u),
            address_mode_v: super::address_mode_to_vk(desc.address_mode_v),
            address_mode_w: super::address_mode_to_vk(desc.address_mode_w),
            anisotropy_enable: vk::Bool32::from(desc.anisotropy_clamp > 1),
            max_anisotropy: f32::from(desc.anisotropy_clamp.max(1)),
            compare_enable: vk::Bool32::from(desc.compare.is_some()),
            compare_op: desc.compare.map_or(vk::CompareOp::NEVER, super::compare_fn_to_vk),
            min_lod: desc.lod_min_clamp,
            max_lod: desc.lod_max_clamp,
            border_color: desc.border_color.map_or(
                vk::BorderColor::FLOAT_TRANSPARENT_BLACK,
                super::border_color_to_vk,
            ),
            ..Default::default()
        };
        // SAFETY: `info` has valid sampler fields for `shared.raw`.
        let raw = unsafe { shared.raw.create_sampler(&info) }
            .map_err(|e| VulkanError::from_vk("vkCreateSampler", e))?;
        Ok(Self {
            inner: Arc::new(VulkanSamplerInner {
                shared: Arc::clone(shared),
                raw,
                last_used_serial: AtomicU64::new(0),
            }),
        })
    }

    #[must_use] pub fn raw(&self) -> vk::Sampler { self.inner.raw }
}

pub(crate) fn binding_type_to_vk(ty: &BindingType) -> (vk::DescriptorType, bool) {
    match ty {
        BindingType::Buffer { ty: BufferBindingType::Uniform, has_dynamic_offset: true, .. } => {
            (vk::DescriptorType::UNIFORM_BUFFER_DYNAMIC, true)
        }
        BindingType::Buffer { ty: BufferBindingType::Uniform, has_dynamic_offset: false, .. } => {
            (vk::DescriptorType::UNIFORM_BUFFER, false)
        }
        BindingType::Buffer { ty: BufferBindingType::Storage { .. }, has_dynamic_offset: true, .. } => {
            (vk::DescriptorType::STORAGE_BUFFER_DYNAMIC, true)
        }
        BindingType::Buffer { ty: BufferBindingType::Storage { .. }, has_dynamic_offset: false, .. } => {
            (vk::DescriptorType::STORAGE_BUFFER, false)
        }
        BindingType::Sampler(_) => (vk::DescriptorType::SAMPLER, false),
        BindingType::Texture { .. } | BindingType::ExternalTexture => (vk::DescriptorType::SAMPLED_IMAGE, false),
        BindingType::StorageTexture { .. } => (vk::DescriptorType::STORAGE_IMAGE, false),
    }
}
pub(crate) struct VulkanTextureViewInner {
    pub(crate) shared: Arc<VulkanDeviceShared>,
    pub(crate) raw: vk::ImageView,
    pub(crate) texture: Option<Arc<VulkanTextureInner>>,
    pub(crate) format: TextureFormat,
    pub(crate) usage: TextureUsages,
    pub(crate) extent: Extent3d,
    pub(crate) sample_count: u32,
    pub(crate) base_mip_level: u32,
    pub(crate) mip_level_count: u32,
    pub(crate) base_array_layer: u32,
    pub(crate) array_layer_count: u32,
    pub(crate) last_used_serial: AtomicU64,
    pub(crate) _live: super::query::VkLive,
}

impl VulkanTextureViewInner {
    pub(crate) fn mark_used(&self, serial: u64) {
        self.last_used_serial.fetch_max(serial, Ordering::AcqRel);
        if let Some(ref tex) = self.texture {
            tex.mark_used(serial);
        }
    }
}

impl Drop for VulkanTextureViewInner {
    fn drop(&mut self) {
        let used = self.last_used_serial.load(Ordering::Acquire);
        self.shared.sync.retire_at(&self.shared, used, RetainedObject::ImageView(self.raw));
    }
}

#[derive(Clone)]
pub struct VulkanTextureView {
    pub(crate) inner: Arc<VulkanTextureViewInner>,
}

impl VulkanTextureView {
    #[must_use] pub fn raw(&self) -> vk::ImageView { self.inner.raw }
    #[must_use] pub fn format(&self) -> TextureFormat { self.inner.format }
    #[must_use] pub(crate) fn usage(&self) -> TextureUsages { self.inner.usage }
    #[must_use] pub fn extent(&self) -> Extent3d { self.inner.extent }
    #[must_use] pub fn sample_count(&self) -> u32 { self.inner.sample_count }
    #[must_use] pub fn texture(&self) -> Option<VulkanTexture> {
        self.inner.texture.as_ref().map(|t| VulkanTexture { inner: Arc::clone(t) })
    }
}