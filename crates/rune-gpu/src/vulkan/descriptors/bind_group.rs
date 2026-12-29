//! Validated `VulkanBindGroup` creation with inline stack scratch and error-path RAII cleanup.

use core::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use rune_alloc::{SmallBuf, SmallVec};

use super::super::buffer::VulkanBuffer;
use super::super::device::VulkanDeviceShared;
use super::super::pass_state::DynamicBufferBinding;
use super::super::query::{VkLive, VulkanExternalTexture};
use super::super::sync::RetainedObject;
use super::super::{VulkanError, check_same_device, vk_ffi as vk};
use super::{VulkanBindGroupLayout, VulkanSampler, VulkanTextureView, binding_type_to_vk};
use crate::types::{
    BindingType, BufferBindingType, BufferSize, BufferUsages, Limits, TextureUsages,
};

/// Stack-inline capacity for transient bind-group creation scratch (covers Rune's 6-7 entry uber
/// and layer bind groups without heap allocation before spilling to `Vec`).
const INLINE_BIND_GROUP_SCRATCH: usize = 12;

/// Resource bound to a single slot of a `VulkanBindGroup`.
pub enum VulkanBindResource<'a> {
    Buffer { buffer: &'a VulkanBuffer, offset: u64, size: Option<u64> },
    Sampler(&'a VulkanSampler),
    TextureView(&'a VulkanTextureView),
    TextureViewArray(&'a [&'a VulkanTextureView]),
    ExternalTexture(&'a VulkanExternalTexture),
}

/// Entry describing one binding in a `VulkanBindGroup`.
pub struct VulkanBindGroupEntry<'a> {
    pub binding: u32,
    pub resource: VulkanBindResource<'a>,
}

#[derive(Clone, Copy, Default)]
struct WriteSpec {
    binding: u32,
    ty: vk::DescriptorType,
    start: usize,
    count: usize,
    is_buf: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct VulkanBindingCounts {
    buffers: usize,
    views: usize,
    samplers: usize,
    dynamic_buffers: usize,
    write_specs: usize,
}

fn count_vulkan_bindings(
    layout: &VulkanBindGroupLayout,
    entries: &[VulkanBindGroupEntry<'_>],
) -> VulkanBindingCounts {
    let mut counts = VulkanBindingCounts {
        dynamic_buffers: layout.dynamic_offset_count as usize,
        write_specs: entries.len(),
        ..Default::default()
    };
    for entry in entries {
        match &entry.resource {
            VulkanBindResource::Buffer { .. } => counts.buffers += 1,
            VulkanBindResource::Sampler(_) => counts.samplers += 1,
            VulkanBindResource::TextureView(_) => counts.views += 1,
            VulkanBindResource::TextureViewArray(views) => {
                let cap = layout
                    .entries
                    .iter()
                    .find(|e| e.binding == entry.binding)
                    .and_then(|e| e.count)
                    .map_or(0, |c| c.get() as usize);
                counts.views = counts.views.saturating_add(views.len().min(cap));
            }
            VulkanBindResource::ExternalTexture(_) => {
                counts.views = counts.views.saturating_add(3);
                if layout.external_params_bindings.iter().any(|&(b, _)| b == entry.binding) {
                    counts.buffers += 1;
                    counts.write_specs += 1;
                }
            }
        }
    }
    counts
}

fn build_descriptor_writes(
    dst_set: vk::DescriptorSet,
    specs: &[WriteSpec],
    buf_slice: &[vk::DescriptorBufferInfo],
    img_slice: &[vk::DescriptorImageInfo],
) -> SmallVec<vk::WriteDescriptorSet, INLINE_BIND_GROUP_SCRATCH> {
    let count = specs.iter().filter(|spec| spec.count > 0).count();
    let mut writes = SmallVec::with_capacity(count);
    for spec in specs {
        if spec.count == 0 {
            continue;
        }
        let mut w = vk::WriteDescriptorSet {
            dst_set,
            dst_binding: spec.binding,
            descriptor_count: spec.count as u32,
            descriptor_type: spec.ty,
            ..Default::default()
        };
        if spec.is_buf {
            w.p_buffer_info = buf_slice[spec.start..spec.start + spec.count].as_ptr();
        } else {
            w.p_image_info = img_slice[spec.start..spec.start + spec.count].as_ptr();
        }
        writes.push(w);
    }
    writes
}

#[cold]
#[inline(never)]
fn sort_dynamic_bindings(dynamic_bindings: &mut [DynamicBufferBinding]) {
    let mut order: SmallVec<(u64, u32), INLINE_BIND_GROUP_SCRATCH> =
        SmallVec::with_capacity(dynamic_bindings.len());
    for (i, b) in dynamic_bindings.iter().enumerate() {
        order.push((u64::from(b.binding), i as u32));
    }
    rune_core::sort::sort_u64_u32_pairs(order.as_mut_slice());
    let mut sorted: SmallBuf<DynamicBufferBinding, INLINE_BIND_GROUP_SCRATCH> =
        SmallBuf::with_capacity(dynamic_bindings.len());
    for &(_, i) in order.as_slice() {
        sorted.push(dynamic_bindings[i as usize]);
    }
    for (dst, item) in dynamic_bindings.iter_mut().zip(sorted) {
        *dst = item;
    }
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
    pub(crate) bound_buffers: SmallBuf<VulkanBuffer, 4>,
    pub(crate) bound_buffer_access: SmallVec<u8, 4>,
    pub(crate) bound_view_layouts: SmallBuf<(VulkanTextureView, vk::ImageLayout), 4>,
    pub(crate) bound_samplers: SmallBuf<VulkanSampler, 2>,
    pub(crate) dynamic_bindings: SmallVec<DynamicBufferBinding, 2>,
    pub(crate) last_used_serial: AtomicU64,
    _live: VkLive,
}

impl VulkanBindGroupInner {
    pub(crate) fn mark_used(&self, serial: u64) {
        if self.last_used_serial.load(Ordering::Relaxed) < serial {
            self.last_used_serial.fetch_max(serial, Ordering::AcqRel);
        }
        for b in &self.bound_buffers { b.inner.mark_used(serial); }
        for (v, _) in &self.bound_view_layouts { v.inner.mark_used(serial); }
        for s in &self.bound_samplers { s.inner.mark_used(serial); }
        if let Some(imm) = &self.layout.immutable_samplers {
            for (_, s) in imm.iter() { s.inner.mark_used(serial); }
        }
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

fn validate_buffer_binding(
    limits: &Limits,
    is_storage: bool,
    min_binding_size: Option<BufferSize>,
    buffer_usage: BufferUsages,
    buffer_size: u64,
    offset: u64,
    size: Option<u64>,
) -> Result<u64, VulkanError> {
    let req_usage = if is_storage { BufferUsages::STORAGE } else { BufferUsages::UNIFORM };
    if !buffer_usage.contains(req_usage) {
        return Err(VulkanError::InvalidArgument("buffer lacks required binding usage"));
    }
    let min_align = u64::from(if is_storage {
        limits.min_storage_buffer_offset_alignment
    } else {
        limits.min_uniform_buffer_offset_alignment
    })
    .max(1);
    if !offset.is_multiple_of(min_align) {
        return Err(VulkanError::InvalidArgument("buffer binding offset is not aligned"));
    }
    if offset >= buffer_size {
        return Err(VulkanError::InvalidArgument("buffer binding offset out of bounds"));
    }
    let range = match size {
        Some(sz) => {
            if sz == 0 || offset.checked_add(sz).is_none_or(|end| end > buffer_size) {
                return Err(VulkanError::InvalidArgument("buffer binding size out of bounds"));
            }
            sz
        }
        None => buffer_size - offset,
    };
    if let Some(min_size) = min_binding_size
        && range < min_size.get()
    {
        return Err(VulkanError::InvalidArgument(
            "buffer binding size is smaller than layout min_binding_size",
        ));
    }
    let max_binding_size = if is_storage {
        limits.max_storage_buffer_binding_size
    } else {
        limits.max_uniform_buffer_binding_size
    };
    if range > max_binding_size {
        return Err(VulkanError::InvalidArgument(
            "buffer binding size exceeds device binding size limit",
        ));
    }
    Ok(range)
}

#[inline]
const fn texture_view_layout_usage(ty: &BindingType) -> Option<(TextureUsages, vk::ImageLayout)> {
    match ty {
        BindingType::Texture { .. } => {
            Some((TextureUsages::TEXTURE_BINDING, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL))
        }
        BindingType::StorageTexture { .. } => {
            Some((TextureUsages::STORAGE_BINDING, vk::ImageLayout::GENERAL))
        }
        BindingType::Buffer { .. } | BindingType::Sampler(_) | BindingType::ExternalTexture => None,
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

        let counts = count_vulkan_bindings(layout, entries);
        let mut buf_infos: SmallVec<vk::DescriptorBufferInfo, INLINE_BIND_GROUP_SCRATCH> =
            SmallVec::with_capacity(counts.buffers);
        let mut img_infos: SmallVec<vk::DescriptorImageInfo, INLINE_BIND_GROUP_SCRATCH> =
            SmallVec::with_capacity(counts.views.saturating_add(counts.samplers));
        let mut write_specs: SmallVec<WriteSpec, INLINE_BIND_GROUP_SCRATCH> =
            SmallVec::with_capacity(counts.write_specs);
        let mut seen_bindings: SmallVec<u32, INLINE_BIND_GROUP_SCRATCH> =
            SmallVec::with_capacity(entries.len());
        let mut bound_buffers: SmallBuf<VulkanBuffer, 4> = SmallBuf::with_capacity(counts.buffers);
        let mut bound_buffer_access: SmallVec<u8, 4> = SmallVec::with_capacity(counts.buffers);
        let mut bound_view_layouts: SmallBuf<(VulkanTextureView, vk::ImageLayout), 4> =
            SmallBuf::with_capacity(counts.views);
        let mut bound_samplers: SmallBuf<VulkanSampler, 2> =
            SmallBuf::with_capacity(counts.samplers);
        let mut dynamic_bindings: SmallVec<DynamicBufferBinding, 2> =
            SmallVec::with_capacity(counts.dynamic_buffers);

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
                    BindingType::Buffer { ty, has_dynamic_offset, min_binding_size },
                    VulkanBindResource::Buffer { buffer, offset, size },
                ) => {
                    check_same_device(shared, &buffer.inner.shared)?;
                    if layout_entry.count.is_some() {
                        return Err(VulkanError::InvalidArgument("buffer binding arrays are unsupported"));
                    }
                    let is_storage = matches!(ty, BufferBindingType::Storage { .. });
                    let range = validate_buffer_binding(
                        &shared.limits,
                        is_storage,
                        *min_binding_size,
                        buffer.usage(),
                        buffer.size(),
                        *offset,
                        *size,
                    )?;
                    if *has_dynamic_offset {
                        dynamic_bindings.push(DynamicBufferBinding {
                            binding: entry.binding,
                            is_storage,
                            base_offset: *offset,
                            bound_size: range,
                            buffer_size: buffer.size(),
                        });
                    }
                    let start = buf_infos.len();
                    buf_infos.push(vk::DescriptorBufferInfo { buffer: buffer.raw(), offset: *offset, range });
                    write_specs.push(WriteSpec {
                        binding: entry.binding,
                        ty: desc_type,
                        start,
                        count: 1,
                        is_buf: true,
                    });
                    let writable = matches!(ty, BufferBindingType::Storage { read_only: false });
                    bound_buffers.push((*buffer).clone());
                    bound_buffer_access.push(super::super::buffer_hazard::binding_buffer_access(layout_entry.visibility, writable));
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
                    write_specs.push(WriteSpec {
                        binding: entry.binding,
                        ty: desc_type,
                        start,
                        count: 1,
                        is_buf: false,
                    });
                    bound_samplers.push((*sampler).clone());
                }
                (ty, VulkanBindResource::TextureView(view)) => {
                    let Some((req_usage, image_layout)) = texture_view_layout_usage(ty) else {
                        return Err(VulkanError::InvalidArgument(
                            "bind group resource variant does not match layout",
                        ));
                    };
                    check_same_device(shared, &view.inner.shared)?;
                    if layout_entry.count.is_some() {
                        return Err(VulkanError::InvalidArgument("expected TextureViewArray for binding array"));
                    }
                    let start = img_infos.len();
                    if !view.usage().contains(req_usage) || view.raw() == vk::ImageView::null() {
                        return Err(VulkanError::InvalidArgument("texture view lacks required binding usage"));
                    }
                    let view_ycbcr = view
                        .inner
                        .texture
                        .as_ref()
                        .and_then(|t| t.ycbcr.as_ref())
                        .map(|y| y.raw);
                    let write_ty = if let Some(imm) = layout.immutable_sampler(entry.binding) {
                        let imm_ycbcr = imm.inner.ycbcr.as_ref().map(|y| y.raw);
                        if view_ycbcr != imm_ycbcr {
                            return Err(VulkanError::InvalidArgument(
                                "texture view YCbCr conversion does not match immutable sampler",
                            ));
                        }
                        vk::DescriptorType::COMBINED_IMAGE_SAMPLER
                    } else if view_ycbcr.is_some() {
                        return Err(VulkanError::InvalidArgument(
                            "YCbCr texture view requires an immutable sampler binding",
                        ));
                    } else {
                        desc_type
                    };
                    img_infos.push(vk::DescriptorImageInfo {
                        sampler: vk::Sampler::null(),
                        image_view: view.raw(),
                        image_layout,
                    });
                    write_specs.push(WriteSpec {
                        binding: entry.binding,
                        ty: write_ty,
                        start,
                        count: 1,
                        is_buf: false,
                    });
                    bound_view_layouts.push(((*view).clone(), image_layout));
                }
                (ty, VulkanBindResource::TextureViewArray(views)) => {
                    let Some((req_usage, image_layout)) = texture_view_layout_usage(ty) else {
                        return Err(VulkanError::InvalidArgument(
                            "bind group resource variant does not match layout",
                        ));
                    };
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
                    for view in *views {
                        check_same_device(shared, &view.inner.shared)?;
                        if !view.usage().contains(req_usage) || view.raw() == vk::ImageView::null() {
                            return Err(VulkanError::InvalidArgument("texture view lacks required binding usage"));
                        }
                        if view.inner.texture.as_ref().is_some_and(|t| t.ycbcr.is_some()) {
                            return Err(VulkanError::InvalidArgument("YCbCr texture view cannot be bound in a binding array"));
                        }
                        img_infos.push(vk::DescriptorImageInfo {
                            sampler: vk::Sampler::null(),
                            image_view: view.raw(),
                            image_layout,
                        });
                        bound_view_layouts.push(((*view).clone(), image_layout));
                    }
                    write_specs.push(WriteSpec {
                        binding: entry.binding,
                        ty: desc_type,
                        start,
                        count: views.len(),
                        is_buf: false,
                    });
                }
                (BindingType::ExternalTexture, VulkanBindResource::ExternalTexture(ext)) => {
                    check_same_device(shared, &ext.shared)?;
                    let img_start = img_infos.len();
                    for plane in ext.planes() {
                        if !plane.usage().contains(TextureUsages::TEXTURE_BINDING)
                            || plane.raw() == vk::ImageView::null()
                        {
                            return Err(VulkanError::InvalidArgument("external texture plane lacks TEXTURE_BINDING usage"));
                        }
                        img_infos.push(vk::DescriptorImageInfo {
                            sampler: vk::Sampler::null(),
                            image_view: plane.raw(),
                            image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                        });
                        bound_view_layouts.push((plane.clone(), vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL));
                    }
                    write_specs.push(WriteSpec {
                        binding: entry.binding,
                        ty: vk::DescriptorType::SAMPLED_IMAGE,
                        start: img_start,
                        count: 3,
                        is_buf: false,
                    });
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
                        write_specs.push(WriteSpec {
                            binding: params_binding,
                            ty: vk::DescriptorType::UNIFORM_BUFFER,
                            start: buf_start,
                            count: 1,
                            is_buf: true,
                        });
                        bound_buffers.push(pb.clone());
                        bound_buffer_access.push(super::super::buffer_hazard::binding_buffer_access(layout_entry.visibility, false));
                    }
                }
                _ => {
                    return Err(VulkanError::InvalidArgument("bind group resource variant does not match layout"));
                }
            }
        }

        let (pool_id, raw) = shared.descriptor_arena.allocate(
            &shared.raw,
            layout.raw,
            layout.has_immutable_samplers(),
        )?;
        let guard = AllocSetGuard { shared, pool_id, set: raw, armed: true };

        // Freeze `buf_infos` and `img_infos` before forming raw pointers in `writes`; neither
        // buffer is moved or reallocated between `build_descriptor_writes` and the Vulkan call.
        let buf_slice = buf_infos.as_slice();
        let img_slice = img_infos.as_slice();
        let writes = build_descriptor_writes(raw, write_specs.as_slice(), buf_slice, img_slice);

        if !writes.is_empty() {
            // SAFETY: `raw` is a fresh descriptor set; `buf_slice` and `img_slice` are frozen
            // borrows of `buf_infos` and `img_infos` (neither moved nor reallocated), and every
            // subslice referenced by `writes` is non-empty and live across the call.
            unsafe { shared.raw.update_descriptor_sets(writes.as_slice(), &[]) };
        }
        if !dynamic_bindings.is_sorted_by_key(|b| b.binding) {
            sort_dynamic_bindings(&mut dynamic_bindings);
        }
        let (pool_id, raw) = guard.disarm();

        Ok(Self {
            inner: Arc::new(VulkanBindGroupInner {
                shared: Arc::clone(shared),
                raw,
                pool_id,
                layout: Arc::clone(layout),
                bound_buffers,
                bound_buffer_access,
                bound_view_layouts,
                bound_samplers,
                dynamic_bindings,
                last_used_serial: AtomicU64::new(0),
                _live: VkLive::new(&shared.counters.bind_groups),
            }),
        })
    }

    #[must_use] pub fn raw(&self) -> vk::DescriptorSet { self.inner.raw }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{
        BindGroupLayoutEntry, BufferDescriptor, BufferSize, BufferUsages, DeviceDescriptor,
        Extent3d, InstanceFlags, Limits, PowerPreference, SamplerBindingType, SamplerDescriptor,
        ShaderStages, StorageTextureAccess, TextureDescriptor, TextureDimension, TextureFormat,
        TextureSampleType, TextureUsages, TextureViewDescriptor, TextureViewDimension,
    };
    use crate::vulkan::{VulkanDevice, VulkanInstance, VulkanQueue};

    fn open_test_device() -> Option<(VulkanDevice, VulkanQueue)> {
        let inst = VulkanInstance::new(InstanceFlags::empty()).ok()?;
        let adapter = inst.request_adapter(PowerPreference::None, None).ok()??;
        adapter.open(&DeviceDescriptor::default()).ok()
    }

    fn dyn_entry(binding: u32, is_storage: bool) -> DynamicBufferBinding {
        DynamicBufferBinding {
            binding,
            is_storage,
            base_offset: u64::from(binding) * 256,
            bound_size: 64,
            buffer_size: 4096,
        }
    }

    #[test]
    fn descriptor_writes_inline_and_spill_keep_stable_pointers() {
        let dst_set = vk::DescriptorSet::from_raw(0x1234);
        for total in [0usize, 7, INLINE_BIND_GROUP_SCRATCH, 16] {
            let mut buf_infos: SmallVec<vk::DescriptorBufferInfo, INLINE_BIND_GROUP_SCRATCH> =
                SmallVec::with_capacity(total);
            let mut img_infos: SmallVec<vk::DescriptorImageInfo, INLINE_BIND_GROUP_SCRATCH> =
                SmallVec::new();
            let mut specs: SmallVec<WriteSpec, INLINE_BIND_GROUP_SCRATCH> =
                SmallVec::with_capacity(total + 1);
            for i in 0..total {
                if i % 3 == 0 {
                    let start = img_infos.len();
                    img_infos.push(vk::DescriptorImageInfo {
                        sampler: vk::Sampler::from_raw(i as u64 + 1),
                        image_view: vk::ImageView::null(),
                        image_layout: vk::ImageLayout::UNDEFINED,
                    });
                    specs.push(WriteSpec {
                        binding: i as u32,
                        ty: vk::DescriptorType::SAMPLER,
                        start,
                        count: 1,
                        is_buf: false,
                    });
                } else {
                    let start = buf_infos.len();
                    buf_infos.push(vk::DescriptorBufferInfo {
                        buffer: vk::Buffer::from_raw(i as u64 + 1),
                        offset: 0,
                        range: 64,
                    });
                    specs.push(WriteSpec {
                        binding: i as u32,
                        ty: vk::DescriptorType::UNIFORM_BUFFER,
                        start,
                        count: 1,
                        is_buf: true,
                    });
                }
            }
            // Empty partially-bound array write must be filtered out.
            specs.push(WriteSpec {
                binding: 99,
                ty: vk::DescriptorType::SAMPLED_IMAGE,
                start: img_infos.len(),
                count: 0,
                is_buf: false,
            });

            let expect_spill = total > INLINE_BIND_GROUP_SCRATCH;
            assert_eq!(buf_infos.spilled(), expect_spill);
            assert!(!img_infos.spilled());

            let buf_slice = buf_infos.as_slice();
            let img_slice = img_infos.as_slice();
            let writes = build_descriptor_writes(dst_set, specs.as_slice(), buf_slice, img_slice);
            assert_eq!(writes.len(), total);
            assert_eq!(writes.spilled(), expect_spill);
            for (w, spec) in writes.as_slice().iter().zip(specs.as_slice().iter().take(total)) {
                assert_eq!(w.dst_set, dst_set);
                assert_eq!(w.dst_binding, spec.binding);
                assert_eq!(w.descriptor_count, spec.count as u32);
                assert_eq!(w.descriptor_type, spec.ty);
                if spec.is_buf {
                    assert_eq!(w.p_buffer_info, buf_slice[spec.start..spec.start + 1].as_ptr());
                } else {
                    assert_eq!(w.p_image_info, img_slice[spec.start..spec.start + 1].as_ptr());
                }
            }
        }
    }

    #[test]
    fn sort_dynamic_bindings_orders_ascending_inline_and_spilled() {
        for raw in [
            vec![],
            vec![3],
            vec![0, 1, 2, 3, 4, 5, 6],
            vec![9, 1, 5, 0, 3, 2, 4],
            (0..16u32).rev().collect::<Vec<_>>(),
            vec![15, 2, 8, 0, 11, 4, 14, 1, 13, 6, 9, 3, 12, 7, 10, 5],
        ] {
            let mut items: Vec<DynamicBufferBinding> =
                raw.iter().map(|&b| dyn_entry(b, b % 2 == 1)).collect();
            if !items.is_sorted_by_key(|b| b.binding) {
                sort_dynamic_bindings(&mut items);
            }
            let mut expected = raw.clone();
            expected.sort_unstable();
            let got: Vec<u32> = items.iter().map(|b| b.binding).collect();
            assert_eq!(got, expected);
            for item in &items {
                assert_eq!(item.base_offset, u64::from(item.binding) * 256);
                assert_eq!(item.is_storage, item.binding % 2 == 1);
            }
        }
    }

    #[test]
    fn seen_bindings_scratch_stays_inline_through_cap_and_spills_past_it() {
        let mut seen: SmallVec<u32, INLINE_BIND_GROUP_SCRATCH> = SmallVec::new();
        for b in 0..INLINE_BIND_GROUP_SCRATCH as u32 {
            assert!(!seen.contains(&b));
            seen.push(b);
            assert!(!seen.spilled());
        }
        assert!(seen.contains(&6));
        for b in INLINE_BIND_GROUP_SCRATCH as u32..16 {
            seen.push(b);
        }
        assert!(seen.spilled());
        assert_eq!(seen.len(), 16);
        assert!(seen.contains(&15));
    }

    #[test]
    fn vulkan_bind_group_inline_spill_and_validation() {
        let Some((device, _queue)) = open_test_device() else { return };
        let ubo = device
            .create_buffer(&BufferDescriptor {
                label: None,
                size: 256,
                usage: BufferUsages::UNIFORM,
                mapped_at_creation: false,
            })
            .expect("create uniform buffer");
        let storage = device
            .create_buffer(&BufferDescriptor {
                label: None,
                size: 256,
                usage: BufferUsages::STORAGE,
                mapped_at_creation: false,
            })
            .expect("create storage buffer");
        let sampler = device.create_sampler(&SamplerDescriptor::default()).expect("create sampler");
        let ubo_entry = |binding, stage, has_dynamic_offset| BindGroupLayoutEntry {
            binding,
            visibility: stage,
            ty: BindingType::Buffer {
                ty: BufferBindingType::Uniform,
                has_dynamic_offset,
                min_binding_size: None,
            },
            count: None,
        };
        let smp_entry = |binding, stage| BindGroupLayoutEntry {
            binding,
            visibility: stage,
            ty: BindingType::Sampler(SamplerBindingType::Filtering),
            count: None,
        };

        // 0 bindings: persistent inline buffers stay empty and do not spill.
        let bgl0 = device.create_bind_group_layout(&[]).expect("bgl0");
        let bg0 = device.create_bind_group(&bgl0, &[]).expect("bg0");
        assert!(bg0.inner.bound_buffers.is_empty() && !bg0.inner.bound_buffers.spilled());
        assert!(bg0.inner.bound_view_layouts.is_empty() && !bg0.inner.bound_view_layouts.spilled());
        assert!(bg0.inner.bound_samplers.is_empty() && !bg0.inner.bound_samplers.spilled());
        assert!(bg0.inner.dynamic_bindings.is_empty() && !bg0.inner.dynamic_bindings.spilled());

        // 7 bindings (uber-like layout) with out-of-order dynamic buffers sorted ascending.
        let bgl7 = device
            .create_bind_group_layout(&[
                ubo_entry(0, ShaderStages::VERTEX, false),
                ubo_entry(1, ShaderStages::VERTEX, true),
                BindGroupLayoutEntry {
                    binding: 2,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Buffer {
                        ty: BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                smp_entry(3, ShaderStages::FRAGMENT),
                smp_entry(4, ShaderStages::FRAGMENT),
                ubo_entry(5, ShaderStages::FRAGMENT, true),
                smp_entry(6, ShaderStages::FRAGMENT),
            ])
            .expect("bgl7");
        let bg7 = device
            .create_bind_group(
                &bgl7,
                &[
                    VulkanBindGroupEntry {
                        binding: 5,
                        resource: VulkanBindResource::Buffer { buffer: &ubo, offset: 0, size: Some(64) },
                    },
                    VulkanBindGroupEntry {
                        binding: 0,
                        resource: VulkanBindResource::Buffer { buffer: &ubo, offset: 0, size: Some(64) },
                    },
                    VulkanBindGroupEntry {
                        binding: 2,
                        resource: VulkanBindResource::Buffer { buffer: &storage, offset: 0, size: Some(64) },
                    },
                    VulkanBindGroupEntry { binding: 3, resource: VulkanBindResource::Sampler(&sampler) },
                    VulkanBindGroupEntry { binding: 4, resource: VulkanBindResource::Sampler(&sampler) },
                    VulkanBindGroupEntry {
                        binding: 1,
                        resource: VulkanBindResource::Buffer { buffer: &ubo, offset: 0, size: Some(128) },
                    },
                    VulkanBindGroupEntry { binding: 6, resource: VulkanBindResource::Sampler(&sampler) },
                ],
            )
            .expect("bg7");
        assert_eq!((bg7.inner.bound_buffers.len(), bg7.inner.bound_buffers.capacity()), (4, 4));
        assert!(!bg7.inner.bound_buffers.spilled());
        assert_eq!((bg7.inner.bound_samplers.len(), bg7.inner.bound_samplers.capacity()), (3, 3));
        assert!(bg7.inner.bound_samplers.spilled());
        assert!(bg7.inner.bound_view_layouts.is_empty() && !bg7.inner.bound_view_layouts.spilled());
        assert_eq!((bg7.inner.dynamic_bindings.len(), bg7.inner.dynamic_bindings.capacity()), (2, 2));
        assert!(!bg7.inner.dynamic_bindings.spilled());
        let dyn_pairs: Vec<(u32, u64)> =
            bg7.inner.dynamic_bindings.iter().map(|b| (b.binding, b.bound_size)).collect();
        assert_eq!(dyn_pairs, [(1, 128), (5, 64)]);

        // 16 uniform bindings (> 12 spill for `buf_infos`, `write_specs`, `seen_bindings`, `writes`).
        let layout16_buf: Vec<_> = (0..16u32)
            .map(|i| ubo_entry(i, if i < 8 { ShaderStages::VERTEX } else { ShaderStages::FRAGMENT }, false))
            .collect();
        let entries16_buf: Vec<_> = (0..16u32)
            .map(|i| VulkanBindGroupEntry {
                binding: i,
                resource: VulkanBindResource::Buffer { buffer: &ubo, offset: 0, size: Some(64) },
            })
            .collect();
        let bgl16_buf = device.create_bind_group_layout(&layout16_buf).expect("bgl16_buf");
        let bg16_buf = device.create_bind_group(&bgl16_buf, &entries16_buf).expect("bg16_buf");
        assert_eq!((bg16_buf.inner.bound_buffers.len(), bg16_buf.inner.bound_buffers.capacity()), (16, 16));
        assert!(bg16_buf.inner.bound_buffers.spilled());
        assert!(bg16_buf.inner.bound_samplers.is_empty() && !bg16_buf.inner.bound_samplers.spilled());
        assert!(bg16_buf.inner.bound_view_layouts.is_empty() && !bg16_buf.inner.bound_view_layouts.spilled());
        assert!(bg16_buf.inner.dynamic_bindings.is_empty() && !bg16_buf.inner.dynamic_bindings.spilled());

        // 16 sampler bindings (> 12 spill for `img_infos`).
        let layout16_smp: Vec<_> = (0..16u32)
            .map(|i| smp_entry(i, if i < 8 { ShaderStages::VERTEX } else { ShaderStages::FRAGMENT }))
            .collect();
        let entries16_smp: Vec<_> = (0..16u32)
            .map(|i| VulkanBindGroupEntry {
                binding: i,
                resource: VulkanBindResource::Sampler(&sampler),
            })
            .collect();
        let bgl16_smp = device.create_bind_group_layout(&layout16_smp).expect("bgl16_smp");
        let bg16_smp = device.create_bind_group(&bgl16_smp, &entries16_smp).expect("bg16_smp");
        assert_eq!((bg16_smp.inner.bound_samplers.len(), bg16_smp.inner.bound_samplers.capacity()), (16, 16));
        assert!(bg16_smp.inner.bound_samplers.spilled());
        assert!(bg16_smp.inner.bound_buffers.is_empty() && !bg16_smp.inner.bound_buffers.spilled());

        // Duplicate binding rejection (inline and spilled).
        let bgl2 = device
            .create_bind_group_layout(&[
                ubo_entry(0, ShaderStages::VERTEX, false),
                ubo_entry(1, ShaderStages::VERTEX, false),
            ])
            .expect("bgl2");
        let dup_inline = device.create_bind_group(
            &bgl2,
            &[
                VulkanBindGroupEntry {
                    binding: 0,
                    resource: VulkanBindResource::Buffer { buffer: &ubo, offset: 0, size: Some(64) },
                },
                VulkanBindGroupEntry {
                    binding: 0,
                    resource: VulkanBindResource::Buffer { buffer: &ubo, offset: 0, size: Some(64) },
                },
            ],
        );
        assert!(matches!(dup_inline, Err(VulkanError::InvalidArgument(_))));

        let mut dup16_entries = entries16_buf;
        dup16_entries[15].binding = 3;
        let dup_spilled = device.create_bind_group(&bgl16_buf, &dup16_entries);
        assert!(matches!(dup_spilled, Err(VulkanError::InvalidArgument(_))));

        // Layout duplicate binding and u32::MAX ExternalTexture synthetic collision rejection.
        let dup_layout = device.create_bind_group_layout(&[
            ubo_entry(0, ShaderStages::VERTEX, false),
            ubo_entry(0, ShaderStages::FRAGMENT, false),
        ]);
        assert!(matches!(dup_layout, Err(VulkanError::InvalidArgument(_))));
        let ext_max_layout = device.create_bind_group_layout(&[BindGroupLayoutEntry {
            binding: u32::MAX,
            visibility: ShaderStages::FRAGMENT,
            ty: BindingType::ExternalTexture,
            count: None,
        }]);
        assert!(matches!(ext_max_layout, Err(VulkanError::InvalidArgument(_))));

        // Buffer usage mismatch, min_binding_size, and ExternalTexture single-view mismatch.
        let bgl_min = device
            .create_bind_group_layout(&[BindGroupLayoutEntry {
                binding: 0,
                visibility: ShaderStages::VERTEX,
                ty: BindingType::Buffer {
                    ty: BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: BufferSize::new(128),
                },
                count: None,
            }])
            .expect("bgl_min");
        assert!(matches!(
            device.create_bind_group(
                &bgl_min,
                &[VulkanBindGroupEntry {
                    binding: 0,
                    resource: VulkanBindResource::Buffer { buffer: &storage, offset: 0, size: Some(128) },
                }],
            ),
            Err(VulkanError::InvalidArgument(_)),
        ));
        assert!(matches!(
            device.create_bind_group(
                &bgl_min,
                &[VulkanBindGroupEntry {
                    binding: 0,
                    resource: VulkanBindResource::Buffer { buffer: &ubo, offset: 0, size: Some(64) },
                }],
            ),
            Err(VulkanError::InvalidArgument(_)),
        ));
        assert!(
            device
                .create_bind_group(
                    &bgl_min,
                    &[VulkanBindGroupEntry {
                        binding: 0,
                        resource: VulkanBindResource::Buffer { buffer: &ubo, offset: 0, size: Some(128) },
                    }],
                )
                .is_ok()
        );

        let ext_bgl = device
            .create_bind_group_layout(&[BindGroupLayoutEntry {
                binding: 0,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::ExternalTexture,
                count: None,
            }])
            .expect("ext_bgl");
        let tex = device
            .create_texture(&TextureDescriptor {
                label: None,
                size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: TextureFormat::Rgba8Unorm,
                usage: TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .expect("tex");
        let view = tex.create_view(&TextureViewDescriptor::default()).expect("view");
        assert!(matches!(
            device.create_bind_group(
                &ext_bgl,
                &[VulkanBindGroupEntry { binding: 0, resource: VulkanBindResource::TextureView(&view) }],
            ),
            Err(VulkanError::InvalidArgument(_)),
        ));
        assert!(matches!(
            device.create_bind_group(
                &ext_bgl,
                &[VulkanBindGroupEntry {
                    binding: 0,
                    resource: VulkanBindResource::TextureViewArray(&[&view]),
                }],
            ),
            Err(VulkanError::InvalidArgument(_)),
        ));

        let max_ubo = device.limits().max_uniform_buffer_binding_size;
        if max_ubo < device.limits().max_buffer_size && max_ubo <= 16 * 1024 * 1024 {
            let oversized_ubo = device
                .create_buffer(&BufferDescriptor {
                    label: None,
                    size: max_ubo + 256,
                    usage: BufferUsages::UNIFORM,
                    mapped_at_creation: false,
                })
                .expect("oversized ubo");
            assert!(matches!(
                device.create_bind_group(
                    &bgl_min,
                    &[VulkanBindGroupEntry {
                        binding: 0,
                        resource: VulkanBindResource::Buffer {
                            buffer: &oversized_ubo,
                            offset: 0,
                            size: None,
                        },
                    }],
                ),
                Err(VulkanError::InvalidArgument(_)),
            ));
            assert!(
                device
                    .create_bind_group(
                        &bgl_min,
                        &[VulkanBindGroupEntry {
                            binding: 0,
                            resource: VulkanBindResource::Buffer {
                                buffer: &oversized_ubo,
                                offset: 0,
                                size: Some(max_ubo),
                            },
                        }],
                    )
                    .is_ok()
            );
        }
    }

    #[test]
    fn validate_buffer_binding_enforces_usage_min_size_and_limits() {
        let mut limits = Limits::defaults();
        limits.min_uniform_buffer_offset_alignment = 256;
        limits.min_storage_buffer_offset_alignment = 32;
        limits.max_uniform_buffer_binding_size = 1024;
        limits.max_storage_buffer_binding_size = 4096;

        // Usage checks: uniform vs storage must match.
        assert!(matches!(
            validate_buffer_binding(&limits, false, None, BufferUsages::STORAGE, 512, 0, Some(64)),
            Err(VulkanError::InvalidArgument(_)),
        ));
        assert!(matches!(
            validate_buffer_binding(&limits, true, None, BufferUsages::UNIFORM, 512, 0, Some(64)),
            Err(VulkanError::InvalidArgument(_)),
        ));
        assert_eq!(
            validate_buffer_binding(
                &limits,
                false,
                None,
                BufferUsages::UNIFORM | BufferUsages::COPY_DST,
                512,
                0,
                Some(64),
            )
            .expect("valid uniform"),
            64,
        );
        assert_eq!(
            validate_buffer_binding(
                &limits,
                true,
                None,
                BufferUsages::STORAGE | BufferUsages::COPY_SRC,
                512,
                32,
                None,
            )
            .expect("valid storage"),
            480,
        );

        // `min_binding_size`: undersized rejected for both explicit and whole-tail bindings.
        let min64 = BufferSize::new(64);
        assert!(matches!(
            validate_buffer_binding(&limits, false, min64, BufferUsages::UNIFORM, 512, 0, Some(63)),
            Err(VulkanError::InvalidArgument(_)),
        ));
        assert!(matches!(
            validate_buffer_binding(&limits, false, min64, BufferUsages::UNIFORM, 319, 256, None),
            Err(VulkanError::InvalidArgument(_)),
        ));
        assert_eq!(
            validate_buffer_binding(&limits, false, min64, BufferUsages::UNIFORM, 320, 256, None)
                .expect("exact min_binding_size"),
            64,
        );

        // `max_uniform_buffer_binding_size` and `max_storage_buffer_binding_size`.
        assert_eq!(
            validate_buffer_binding(&limits, false, None, BufferUsages::UNIFORM, 2048, 0, Some(1024))
                .expect("exact uniform limit"),
            1024,
        );
        assert!(matches!(
            validate_buffer_binding(&limits, false, None, BufferUsages::UNIFORM, 2048, 0, Some(1025)),
            Err(VulkanError::InvalidArgument(_)),
        ));
        assert!(matches!(
            validate_buffer_binding(&limits, false, None, BufferUsages::UNIFORM, 1025, 0, None),
            Err(VulkanError::InvalidArgument(_)),
        ));
        assert_eq!(
            validate_buffer_binding(&limits, true, None, BufferUsages::STORAGE, 8192, 0, Some(4096))
                .expect("exact storage limit"),
            4096,
        );
        assert!(matches!(
            validate_buffer_binding(&limits, true, None, BufferUsages::STORAGE, 8192, 0, Some(4097)),
            Err(VulkanError::InvalidArgument(_)),
        ));

        // Existing alignment and bounds invariants remain intact.
        assert!(matches!(
            validate_buffer_binding(&limits, false, None, BufferUsages::UNIFORM, 512, 16, Some(64)),
            Err(VulkanError::InvalidArgument(_)),
        ));
        assert!(matches!(
            validate_buffer_binding(&limits, true, None, BufferUsages::STORAGE, 512, 512, None),
            Err(VulkanError::InvalidArgument(_)),
        ));
        assert!(matches!(
            validate_buffer_binding(&limits, true, None, BufferUsages::STORAGE, 512, 0, Some(0)),
            Err(VulkanError::InvalidArgument(_)),
        ));
        assert!(matches!(
            validate_buffer_binding(&limits, true, None, BufferUsages::STORAGE, 512, 256, Some(257)),
            Err(VulkanError::InvalidArgument(_)),
        ));
    }

    #[test]
    fn texture_view_layout_usage_rejects_external_texture_and_non_views() {
        assert_eq!(
            texture_view_layout_usage(&BindingType::Texture {
                sample_type: TextureSampleType::Float { filterable: true },
                view_dimension: TextureViewDimension::D2,
                multisampled: false,
            }),
            Some((TextureUsages::TEXTURE_BINDING, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)),
        );
        assert_eq!(
            texture_view_layout_usage(&BindingType::StorageTexture {
                access: StorageTextureAccess::WriteOnly,
                format: TextureFormat::Rgba8Unorm,
                view_dimension: TextureViewDimension::D2,
            }),
            Some((TextureUsages::STORAGE_BINDING, vk::ImageLayout::GENERAL)),
        );
        assert_eq!(texture_view_layout_usage(&BindingType::ExternalTexture), None);
        assert_eq!(
            texture_view_layout_usage(&BindingType::Buffer {
                ty: BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            }),
            None,
        );
        assert_eq!(
            texture_view_layout_usage(&BindingType::Sampler(SamplerBindingType::Filtering)),
            None,
        );
    }
}
