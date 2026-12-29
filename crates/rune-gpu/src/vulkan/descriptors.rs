//! Direct Vulkan descriptor set layouts, chunked `DescriptorArena`, validated `VulkanBindGroup`,
//! `VulkanPipelineLayout`, and `VulkanSampler`.
//!
//! Enforces strict binding validation (P0-4), cross-device `Arc::ptr_eq` checks (P0-5),
//! `descriptor_binding_partially_bound` gating (P1-9), error-path RAII cleanup (P1-10), and
//! cycle-free `RetainedObject` retirement (P1-4).

use core::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rune_alloc::SmallVec;

use super::vk_ffi as vk;

mod bind_group;

pub use bind_group::{VulkanBindGroup, VulkanBindGroupEntry, VulkanBindResource};

use super::{VulkanError, check_same_device, lock_unpoison};
use super::device::{VulkanDeviceShared, VulkanTexture, VulkanTextureInner};
use super::sync::RetainedObject;
use crate::types::{
    BindGroupLayoutEntry, BindingType, BufferBindingType, Extent3d, Label, SamplerDescriptor,
    TextureFormat, TextureUsages,
};

const MAX_SETS_PER_CHUNK: u32 = 256;
const MAX_COMBINED_SETS_PER_CHUNK: u32 = 64;
const INLINE_LAYOUT_BINDINGS: usize = 16;
const INLINE_EXTERNAL_PARAMS_BINDINGS: usize = 4;

/// Concrete `VkDescriptorSetLayout` wrapper.
pub struct VulkanBindGroupLayout {
    pub(crate) shared: Arc<VulkanDeviceShared>,
    pub(crate) raw: vk::DescriptorSetLayout,
    pub(crate) entries: Vec<BindGroupLayoutEntry>,
    pub(crate) dynamic_offset_count: u32,
    /// Maps each `BindingType::ExternalTexture` declared binding index to its companion
    /// 208-byte `ExternalTextureParams` `UNIFORM_BUFFER` binding index.
    pub(crate) external_params_bindings: SmallVec<(u32, u32), INLINE_EXTERNAL_PARAMS_BINDINGS>,
    /// Optional immutable samplers turning declared non-array `BindingType::Texture` slots into
    /// `VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER` bindings (e.g. `VkSamplerYcbcrConversion`).
    pub(crate) immutable_samplers: Option<Box<[(u32, VulkanSampler)]>>,
}

struct PlannedBindGroupLayout {
    vk_bindings: SmallVec<vk::DescriptorSetLayoutBinding, INLINE_LAYOUT_BINDINGS>,
    binding_flags: SmallVec<vk::DescriptorBindingFlags, INLINE_LAYOUT_BINDINGS>,
    external_params_bindings: SmallVec<(u32, u32), INLINE_EXTERNAL_PARAMS_BINDINGS>,
    needs_indexing_flags: bool,
    dynamic_offset_count: u32,
}

fn plan_bind_group_layout_bindings(
    entries: &[BindGroupLayoutEntry],
    has_descriptor_binding_partially_bound: bool,
) -> Result<PlannedBindGroupLayout, VulkanError> {
    let mut vk_bindings: SmallVec<vk::DescriptorSetLayoutBinding, INLINE_LAYOUT_BINDINGS> =
        SmallVec::with_capacity(entries.len());
    let mut binding_flags: SmallVec<vk::DescriptorBindingFlags, INLINE_LAYOUT_BINDINGS> =
        SmallVec::with_capacity(entries.len());
    let mut external_params_bindings: SmallVec<(u32, u32), INLINE_EXTERNAL_PARAMS_BINDINGS> =
        SmallVec::new();
    let mut needs_indexing_flags = false;
    let mut dynamic_offset_count = 0u32;
    let mut next_synthetic_binding = entries
        .iter()
        .map(|e| e.binding)
        .max()
        .map_or(Some(0), |m| m.checked_add(1));

    for (idx, entry) in entries.iter().enumerate() {
        if entries[..idx].iter().any(|prev| prev.binding == entry.binding) {
            return Err(VulkanError::InvalidArgument("duplicate bind group layout entry binding"));
        }
        let stages = super::shader_stages_to_vk(entry.visibility);
        if matches!(entry.ty, BindingType::ExternalTexture) {
            if entry.count.is_some() {
                return Err(VulkanError::InvalidArgument(
                    "external texture binding arrays are unsupported",
                ));
            }
            let Some(params_binding) = next_synthetic_binding else {
                return Err(VulkanError::InvalidArgument(
                    "external texture companion binding index overflow",
                ));
            };
            next_synthetic_binding = params_binding.checked_add(1);
            // Multi-plane external texture: 3 SAMPLED_IMAGE descriptors at entry.binding +
            // companion 208-byte ExternalTextureParams UNIFORM_BUFFER at a non-colliding slot.
            vk_bindings.push(vk::DescriptorSetLayoutBinding { binding: entry.binding, descriptor_type: vk::DescriptorType::SAMPLED_IMAGE, descriptor_count: 3, stage_flags: stages, ..Default::default() });
            binding_flags.push(vk::DescriptorBindingFlags::empty());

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
        let flag = if entry.count.is_some() && has_descriptor_binding_partially_bound {
            needs_indexing_flags = true;
            vk::DescriptorBindingFlags::PARTIALLY_BOUND
        } else {
            vk::DescriptorBindingFlags::empty()
        };
        binding_flags.push(flag);
    }

    Ok(PlannedBindGroupLayout {
        vk_bindings,
        binding_flags,
        external_params_bindings,
        needs_indexing_flags,
        dynamic_offset_count,
    })
}

impl VulkanBindGroupLayout {
    pub(crate) fn new(
        shared: &Arc<VulkanDeviceShared>,
        entries: &[BindGroupLayoutEntry],
    ) -> Result<Self, VulkanError> {
        Self::new_with_immutable_samplers(shared, entries, &[])
    }

    pub(crate) fn new_with_immutable_samplers(
        shared: &Arc<VulkanDeviceShared>,
        entries: &[BindGroupLayoutEntry],
        immutable_samplers: &[(u32, VulkanSampler)],
    ) -> Result<Self, VulkanError> {
        let mut planned = plan_bind_group_layout_bindings(
            entries,
            shared.has_descriptor_binding_partially_bound,
        )?;
        let raw_samplers: Vec<vk::Sampler> =
            immutable_samplers.iter().map(|(_, s)| s.raw()).collect();
        for (i, (binding, sampler)) in immutable_samplers.iter().enumerate() {
            check_same_device(shared, &sampler.inner.shared)?;
            if immutable_samplers[..i].iter().any(|(prev, _)| prev == binding) {
                return Err(VulkanError::InvalidArgument("duplicate immutable sampler binding"));
            }
            let Some(entry) = entries.iter().find(|e| e.binding == *binding) else {
                return Err(VulkanError::InvalidArgument("immutable sampler binding not in layout"));
            };
            if !matches!(entry.ty, BindingType::Texture { .. }) || entry.count.is_some() {
                return Err(VulkanError::InvalidArgument(
                    "immutable sampler requires a non-array texture binding",
                ));
            }
            if let Some(vk_b) = planned.vk_bindings.iter_mut().find(|b| b.binding == *binding) {
                vk_b.descriptor_type = vk::DescriptorType::COMBINED_IMAGE_SAMPLER;
                vk_b.p_immutable_samplers = &raw_samplers[i];
            }
        }

        let mut flags_info = vk::DescriptorSetLayoutBindingFlagsCreateInfo { binding_count: planned.binding_flags.len() as u32, p_binding_flags: planned.binding_flags.as_ptr(), ..Default::default() };
        let mut create_info = vk::DescriptorSetLayoutCreateInfo { binding_count: planned.vk_bindings.len() as u32, p_bindings: planned.vk_bindings.as_ptr(), ..Default::default() };
        if planned.needs_indexing_flags {
            // SAFETY: both structs have Vulkan headers and stay live across `vkCreateDescriptorSetLayout`.
            unsafe { vk::push_next(&mut create_info, &mut flags_info) };
        }

        // SAFETY: `create_info`, `raw_samplers`, and optional `flags_info` stay live and unmoved.
        let raw = unsafe { shared.raw.create_descriptor_set_layout(&create_info) }
            .map_err(|e| VulkanError::from_vk("vkCreateDescriptorSetLayout", e))?;
        let stored_imm = (!immutable_samplers.is_empty())
            .then(|| immutable_samplers.to_vec().into_boxed_slice());

        Ok(Self {
            shared: Arc::clone(shared),
            raw,
            entries: entries.to_vec(),
            dynamic_offset_count: planned.dynamic_offset_count,
            external_params_bindings: planned.external_params_bindings,
            immutable_samplers: stored_imm,
        })
    }

    #[inline]
    #[must_use]
    pub(crate) fn has_immutable_samplers(&self) -> bool {
        self.immutable_samplers.is_some()
    }

    #[inline]
    #[must_use]
    pub(crate) fn immutable_sampler(&self, binding: u32) -> Option<&VulkanSampler> {
        self.immutable_samplers
            .as_deref()?
            .iter()
            .find(|(b, _)| *b == binding)
            .map(|(_, s)| s)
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
            && immutable_samplers_match(
                self.immutable_samplers.as_deref(),
                other.immutable_samplers.as_deref(),
            )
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

fn immutable_samplers_match(
    a: Option<&[(u32, VulkanSampler)]>,
    b: Option<&[(u32, VulkanSampler)]>,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.len() == b.len()
                && a.iter().all(|(ab, asmp)| {
                    b.iter().any(|(bb, bsmp)| ab == bb && asmp.raw() == bsmp.raw())
                })
        }
        _ => false,
    }
}

struct PoolChunk {
    id: u64,
    raw: vk::DescriptorPool,
    live_sets: u32,
    has_combined: bool,
}

struct ArenaState {
    next_id: u64,
    chunks: Vec<PoolChunk>,
}

/// Chunked `VkDescriptorPool` allocator growing on demand, reusing under-capacity chunks, freeing
/// empty non-tail chunks on `free`, and releasing all empty chunks at idle rest outside the mutex.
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

    fn try_allocate_existing_with(
        &self,
        has_combined: bool,
        mut alloc_from_pool: impl FnMut(vk::DescriptorPool) -> vk::VkResult<vk::DescriptorSet>,
    ) -> Result<Option<(u64, vk::DescriptorSet)>, VulkanError> {
        let max_sets = if has_combined { MAX_COMBINED_SETS_PER_CHUNK } else { MAX_SETS_PER_CHUNK };
        let mut state = lock_unpoison(&self.state);
        for chunk in state.chunks.iter_mut().rev() {
            if chunk.has_combined != has_combined || chunk.live_sets >= max_sets {
                continue;
            }
            match alloc_from_pool(chunk.raw) {
                Ok(set) => {
                    chunk.live_sets += 1;
                    return Ok(Some((chunk.id, set)));
                }
                Err(vk::Result::ERROR_OUT_OF_POOL_MEMORY | vk::Result::ERROR_FRAGMENTED_POOL) => {}
                Err(err) => return Err(VulkanError::from_vk("vkAllocateDescriptorSets", err)),
            }
        }
        Ok(None)
    }

    pub(crate) fn allocate(
        &self,
        raw: &vk::Device,
        layout: vk::DescriptorSetLayout,
        has_combined: bool,
    ) -> Result<(u64, vk::DescriptorSet), VulkanError> {
        let layouts = [layout];
        if let Some(allocated) = self.try_allocate_existing_with(has_combined, |descriptor_pool| {
            let info = vk::DescriptorSetAllocateInfo { descriptor_pool, descriptor_set_count: layouts.len() as u32, p_set_layouts: layouts.as_ptr(), ..Default::default() };
            let mut sets = [vk::DescriptorSet::null(); 1];
            // SAFETY: `descriptor_pool` and `layout` are live handles on `raw`, synchronized by `self.state`, and `sets.len() == info.descriptor_set_count`.
            unsafe { raw.allocate_descriptor_sets_into(&info, &mut sets) }?;
            Ok(sets[0])
        })? {
            return Ok(allocated);
        }

        let max_sets = if has_combined { MAX_COMBINED_SETS_PER_CHUNK } else { MAX_SETS_PER_CHUNK };
        // Multi-planar / external-format YCbCr immutable samplers can consume multiple
        // COMBINED_IMAGE_SAMPLER descriptors per set; keep them in dedicated chunks so normal UI
        // descriptor pools pay zero extra memory.
        let pool_sizes = [
            vk::DescriptorPoolSize { ty: vk::DescriptorType::UNIFORM_BUFFER, descriptor_count: max_sets * 4 },
            vk::DescriptorPoolSize { ty: vk::DescriptorType::UNIFORM_BUFFER_DYNAMIC, descriptor_count: max_sets * 2 },
            vk::DescriptorPoolSize { ty: vk::DescriptorType::STORAGE_BUFFER, descriptor_count: max_sets * 4 },
            vk::DescriptorPoolSize { ty: vk::DescriptorType::STORAGE_BUFFER_DYNAMIC, descriptor_count: max_sets * 2 },
            vk::DescriptorPoolSize { ty: vk::DescriptorType::SAMPLER, descriptor_count: max_sets * 4 },
            vk::DescriptorPoolSize { ty: vk::DescriptorType::SAMPLED_IMAGE, descriptor_count: max_sets * 8 },
            vk::DescriptorPoolSize { ty: vk::DescriptorType::STORAGE_IMAGE, descriptor_count: max_sets * 4 },
            vk::DescriptorPoolSize { ty: vk::DescriptorType::COMBINED_IMAGE_SAMPLER, descriptor_count: max_sets * 4 },
        ];
        let size_count = if has_combined { pool_sizes.len() } else { pool_sizes.len() - 1 };
        let pool_info = vk::DescriptorPoolCreateInfo { flags: vk::DescriptorPoolCreateFlags::FREE_DESCRIPTOR_SET, max_sets, pool_size_count: size_count as u32, p_pool_sizes: pool_sizes.as_ptr(), ..Default::default() };
        // SAFETY: `pool_info` has positive `max_sets` and valid `pool_sizes`.
        let pool = unsafe { raw.create_descriptor_pool(&pool_info) }
            .map_err(|e| VulkanError::from_vk("vkCreateDescriptorPool", e))?;

        let alloc_info = vk::DescriptorSetAllocateInfo { descriptor_pool: pool, descriptor_set_count: layouts.len() as u32, p_set_layouts: layouts.as_ptr(), ..Default::default() };
        let mut sets = [vk::DescriptorSet::null(); 1];
        // SAFETY: `pool` was freshly created exclusively by this call, and `sets.len() == alloc_info.descriptor_set_count`.
        if let Err(err) = unsafe { raw.allocate_descriptor_sets_into(&alloc_info, &mut sets) } {
            // SAFETY: `pool` has zero allocated sets; destroy on failure.
            unsafe { raw.destroy_descriptor_pool(pool) };
            return Err(VulkanError::from_vk("vkAllocateDescriptorSets(fresh)", err));
        }

        let mut state = lock_unpoison(&self.state);
        let id = state.next_id;
        state.next_id += 1;
        state.chunks.push(PoolChunk { id, raw: pool, live_sets: 1, has_combined });
        Ok((id, sets[0]))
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

    fn take_empty_pools(&self, rest: bool) -> Vec<vk::DescriptorPool> {
        if !rest {
            return Vec::new();
        }
        let mut state = lock_unpoison(&self.state);
        let mut dead = Vec::new();
        state.chunks.retain(|chunk| {
            if chunk.live_sets == 0 {
                dead.push(chunk.raw);
                false
            } else {
                true
            }
        });
        if state.chunks.is_empty() {
            state.chunks.shrink_to_fit();
        }
        dead
    }

    /// Destroys all empty (`live_sets == 0`) descriptor pools outside `self.state` when `rest` is
    /// `true`, preserving the warm empty tail chunk during active frames (`!rest`).
    pub(crate) fn trim_idle(&self, raw: &vk::Device, rest: bool) {
        for pool in self.take_empty_pools(rest) {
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

pub(crate) struct VulkanYcbcrConversionInner {
    pub(crate) shared: Arc<VulkanDeviceShared>,
    pub(crate) raw: vk::SamplerYcbcrConversion,
    pub(crate) vk_format: vk::Format,
    pub(crate) last_used_serial: AtomicU64,
}

impl VulkanYcbcrConversionInner {
    pub(crate) fn mark_used(&self, serial: u64) {
        if self.last_used_serial.load(Ordering::Relaxed) < serial {
            self.last_used_serial.fetch_max(serial, Ordering::AcqRel);
        }
    }
}

impl Drop for VulkanYcbcrConversionInner {
    fn drop(&mut self) {
        let used = self.last_used_serial.load(Ordering::Acquire);
        self.shared.sync.retire_at(
            &self.shared,
            used,
            RetainedObject::SamplerYcbcrConversion(self.raw),
        );
    }
}

pub(crate) struct VulkanSamplerInner {
    pub(crate) shared: Arc<VulkanDeviceShared>,
    pub(crate) raw: vk::Sampler,
    pub(crate) ycbcr: Option<Arc<VulkanYcbcrConversionInner>>,
    pub(crate) last_used_serial: AtomicU64,
}

impl VulkanSamplerInner {
    pub(crate) fn mark_used(&self, serial: u64) {
        if self.last_used_serial.load(Ordering::Relaxed) < serial {
            self.last_used_serial.fetch_max(serial, Ordering::AcqRel);
        }
        if let Some(ycbcr) = &self.ycbcr {
            ycbcr.mark_used(serial);
        }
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
                ycbcr: None,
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
static NEXT_VIEW_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) struct VulkanTextureViewInner {
    pub(crate) shared: Arc<VulkanDeviceShared>,
    pub(crate) raw: vk::ImageView,
    pub(crate) view_id: u64,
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
    /// For per-acquisition swapchain view aliases, pins the owning root `VulkanTextureViewInner`
    /// that controls `VkImageView` destruction, `FramebufferCache` eviction, and `_live`.
    pub(crate) owner: Option<Arc<VulkanTextureViewInner>>,
    pub(crate) _live: Option<super::query::VkLive>,
}

impl VulkanTextureViewInner {
    #[inline]
    pub(crate) fn next_view_id() -> u64 {
        NEXT_VIEW_ID.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn mark_used(&self, serial: u64) {
        if self.last_used_serial.load(Ordering::Relaxed) < serial {
            self.last_used_serial.fetch_max(serial, Ordering::AcqRel);
        }
        if let Some(owner) = &self.owner {
            owner.mark_used(serial);
        }
        if let Some(tex) = &self.texture {
            tex.mark_used(serial);
        }
    }
}

impl Drop for VulkanTextureViewInner {
    fn drop(&mut self) {
        let used = self.last_used_serial.load(Ordering::Acquire);
        if let Some(owner) = &self.owner {
            owner.last_used_serial.fetch_max(used, Ordering::AcqRel);
            return;
        }
        if self.raw == vk::ImageView::null() {
            return;
        }
        if self.usage.contains(TextureUsages::RENDER_ATTACHMENT) {
            // Enqueue and flush dependent framebuffers before retiring the `VkImageView`
            // (only `RENDER_ATTACHMENT` views can enter `FramebufferCache`).
            self.shared.framebuffers.remove_view(&self.shared, self.view_id);
        }
        self.shared.sync.retire_image_view_at(&self.shared, used, self.raw);
    }
}

#[derive(Clone)]
pub struct VulkanTextureView {
    pub(crate) inner: Arc<VulkanTextureViewInner>,
}

impl VulkanTextureView {
    /// Returns a view sharing `owner`'s `vk::ImageView` and `view_id` while binding `texture` as
    /// its backing [`VulkanTextureInner`] (preserving per-acquisition layout and monotonic
    /// `frame_live`). Reuses `owner` directly when it already points at `texture`.
    #[must_use]
    pub(crate) fn from_cached_owner(
        owner: Arc<VulkanTextureViewInner>,
        texture: Arc<VulkanTextureInner>,
    ) -> Self {
        if owner.texture.as_ref().is_some_and(|t| Arc::ptr_eq(t, &texture)) {
            return Self { inner: owner };
        }
        debug_assert!(owner.owner.is_none(), "cached swapchain view owner must be root");
        debug_assert_ne!(
            owner.raw,
            vk::ImageView::null(),
            "cached swapchain view owner must have non-null VkImageView",
        );
        Self {
            inner: Arc::new(VulkanTextureViewInner {
                shared: Arc::clone(&owner.shared),
                raw: owner.raw,
                view_id: owner.view_id,
                texture: Some(texture),
                format: owner.format,
                usage: owner.usage,
                extent: owner.extent,
                sample_count: owner.sample_count,
                base_mip_level: owner.base_mip_level,
                mip_level_count: owner.mip_level_count,
                base_array_layer: owner.base_array_layer,
                array_layer_count: owner.array_layer_count,
                last_used_serial: AtomicU64::new(0),
                owner: Some(owner),
                _live: None,
            }),
        }
    }

    #[must_use] pub fn raw(&self) -> vk::ImageView { self.inner.raw }
    #[must_use] pub(crate) fn id(&self) -> u64 { self.inner.view_id }
    #[must_use] pub fn format(&self) -> TextureFormat { self.inner.format }
    #[must_use] pub(crate) fn usage(&self) -> TextureUsages { self.inner.usage }
    #[must_use] pub fn extent(&self) -> Extent3d { self.inner.extent }
    #[must_use] pub fn sample_count(&self) -> u32 { self.inner.sample_count }
    #[must_use] pub fn texture(&self) -> Option<VulkanTexture> {
        self.inner.texture.as_ref().map(|t| VulkanTexture { inner: Arc::clone(t) })
    }
}

#[cfg(test)]
#[path = "descriptors_tests.rs"]
mod descriptors_tests;
