//! Direct Vulkan query pools (`VulkanQuerySet`), external textures (`VulkanExternalTexture`),
//! live diagnostic counters (`VulkanCounters`), and extended command/pass operations
//! (`copy_texture_to_texture`, `clear_buffer`, `clear_texture`, `write_timestamp`,
//! `resolve_query_set`, `set_immediates`, indirect draws/dispatches, `with_raw_vk_cmd`).

use core::ops::Range;
use core::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use super::vk_ffi as vk;

#[path = "query_validate.rs"]
pub(crate) mod validate;

use crate::types::{
    BufferDescriptor, BufferUsages, ExternalTextureDescriptor, ExternalTextureParams, Extent3d,
    ImageSubresourceRange, InternalCounters, Label, MapMode, Origin3d,
    QUERY_RESOLVE_BUFFER_ALIGNMENT, QuerySetDescriptor, QueryType, TextureAspect, TextureDimension,
    TextureUsages,
};

use super::command::{VulkanCommandEncoder, VulkanComputePass, VulkanRenderPass};
use super::descriptors::VulkanTextureView;
use super::device::{TextureMemoryKind, VulkanDeviceShared, VulkanTexture};
use super::readback::VulkanBuffer;
use super::copy_check::{BufferSpan, CopyTextureMeta};
use super::sync::RetainedObject;
use super::sync::pending_init::{is_full_texture_clear_range, is_full_texture_copy_overwrite};
use super::{VulkanError, check_same_device, state_for_layout, validate_buffer_span};

/// Live atomic resource counters reported via `Device::get_internal_counters`.
#[derive(Default)]
pub(crate) struct VulkanCounters {
    pub(crate) buffers: Arc<AtomicIsize>,
    pub(crate) textures: Arc<AtomicIsize>,
    pub(crate) texture_views: Arc<AtomicIsize>,
    pub(crate) bind_groups: Arc<AtomicIsize>,
    pub(crate) render_pipelines: Arc<AtomicIsize>,
    pub(crate) query_sets: Arc<AtomicIsize>,
}

impl VulkanCounters {
    pub(crate) fn snapshot(&self) -> InternalCounters {
        let c = InternalCounters::default();
        c.hal.buffers.set(self.buffers.load(Ordering::Relaxed));
        c.hal.textures.set(self.textures.load(Ordering::Relaxed));
        c.hal.texture_views.set(self.texture_views.load(Ordering::Relaxed));
        c.hal.bind_groups.set(self.bind_groups.load(Ordering::Relaxed));
        c.hal.render_pipelines.set(self.render_pipelines.load(Ordering::Relaxed));
        c.hal.query_sets.set(self.query_sets.load(Ordering::Relaxed));
        c
    }
}

/// RAII live counter guard for Vulkan resources.
pub(crate) struct VkLive(Arc<AtomicIsize>);

impl VkLive {
    pub(crate) fn new(counter: &Arc<AtomicIsize>) -> Self {
        counter.fetch_add(1, Ordering::Relaxed);
        Self(Arc::clone(counter))
    }
}

impl Drop for VkLive {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

pub(crate) struct VulkanQuerySetInner {
    pub(crate) shared: Arc<VulkanDeviceShared>,
    pub(crate) raw: vk::QueryPool,
    pub(crate) ty: QueryType,
    pub(crate) count: u32,
    pub(crate) written: Mutex<Vec<bool>>,
    pub(crate) last_used_serial: AtomicU64,
    _live: VkLive,
}

impl VulkanQuerySetInner {
    pub(crate) fn mark_used(&self, serial: u64) {
        if self.last_used_serial.load(Ordering::Relaxed) < serial {
            self.last_used_serial.fetch_max(serial, Ordering::AcqRel);
        }
    }
}

impl Drop for VulkanQuerySetInner {
    fn drop(&mut self) {
        let used = self.last_used_serial.load(Ordering::Acquire);
        self.shared
            .sync
            .retire_at(&self.shared, used, RetainedObject::QueryPool(self.raw));
    }
}

/// Concrete Vulkan `VkQueryPool` handle for occlusion and timestamp queries.
#[derive(Clone)]
pub struct VulkanQuerySet {
    pub(crate) inner: Arc<VulkanQuerySetInner>,
}

impl VulkanQuerySet {
    pub(crate) fn new(
        shared: &Arc<VulkanDeviceShared>,
        desc: &QuerySetDescriptor<Label<'_>>,
    ) -> Result<Self, VulkanError> {
        let vk_ty = validate::validate_query_set_desc(desc.ty, desc.count, shared.features)?;
        let info = vk::QueryPoolCreateInfo { query_type: vk_ty, query_count: desc.count, ..Default::default() };
        // SAFETY: `info` has a supported query type and `query_count` in `1..=QUERY_SET_MAX_QUERIES` on `shared.raw`.
        let raw = unsafe { shared.raw.create_query_pool(&info) }
            .map_err(|e| VulkanError::from_vk("vkCreateQueryPool", e))?;
        Ok(Self {
            inner: Arc::new(VulkanQuerySetInner {
                shared: Arc::clone(shared),
                raw,
                ty: desc.ty,
                count: desc.count,
                written: Mutex::new(vec![false; desc.count as usize]),
                last_used_serial: AtomicU64::new(0),
                _live: VkLive::new(&shared.counters.query_sets),
            }),
        })
    }

    #[must_use]
    pub fn raw(&self) -> vk::QueryPool {
        self.inner.raw
    }

    #[must_use]
    pub fn query_type(&self) -> QueryType {
        self.inner.ty
    }

    #[must_use]
    pub fn count(&self) -> u32 {
        self.inner.count
    }

    pub(crate) fn snapshot_written(&self) -> Vec<bool> {
        self.inner.written.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(crate) fn apply_reset(&self, range: &Range<u32>) {
        let mut guard = self.inner.written.lock().unwrap_or_else(|e| e.into_inner());
        for i in range.start..range.end {
            if let Some(slot) = guard.get_mut(i as usize) {
                *slot = false;
            }
        }
    }

    pub(crate) fn apply_write(&self, index: u32) {
        let mut guard = self.inner.written.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = guard.get_mut(index as usize) {
            *slot = true;
        }
    }
}

/// Query reset/write operation recorded during encoding and committed to `VulkanQuerySet` ONLY
/// upon successful `Queue::submit` (P1-2: abandoned encoders never mark queries written).
pub(crate) enum QueryStateOp {
    Reset { query_set: VulkanQuerySet, range: Range<u32> },
    Write { query_set: VulkanQuerySet, index: u32 },
}

/// Concrete Vulkan external texture holding up to 3 plane views and a 208-byte
/// [`ExternalTextureParams`] uniform buffer.
#[derive(Clone)]
pub struct VulkanExternalTexture {
    pub(crate) shared: Arc<VulkanDeviceShared>,
    planes: [VulkanTextureView; 3],
    params_buffer: VulkanBuffer,
    params: ExternalTextureParams,
}

impl VulkanExternalTexture {
    pub(crate) fn new(
        shared: &Arc<VulkanDeviceShared>,
        desc: &ExternalTextureDescriptor<Label<'_>>,
        planes: &[&VulkanTextureView],
    ) -> Result<Self, VulkanError> {
        let expected = desc.num_planes();
        if planes.len() != expected {
            return Err(VulkanError::InvalidArgument(
                "external texture plane count does not match format",
            ));
        }
        for view in planes {
            check_same_device(shared, &view.inner.shared)?;
        }
        let p0 = planes[0].clone();
        let p1 = planes.get(1).copied().unwrap_or(planes[0]).clone();
        let p2 = planes.get(2).copied().unwrap_or(planes[0]).clone();
        let params = ExternalTextureParams::from_desc(desc);
        let params_buffer = VulkanBuffer::new(
            shared,
            &BufferDescriptor {
                label: desc.label,
                size: params.as_bytes().len() as u64,
                usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
                mapped_at_creation: true,
            },
        )?;
        {
            let mut mapped = params_buffer.get_mapped_range_mut(0..params.as_bytes().len() as u64)?;
            mapped.copy_from_slice(params.as_bytes());
        }
        params_buffer.unmap()?;
        Ok(Self {
            shared: Arc::clone(shared),
            planes: [p0, p1, p2],
            params_buffer,
            params,
        })
    }

    #[must_use]
    pub fn planes(&self) -> &[VulkanTextureView; 3] {
        &self.planes
    }

    #[must_use]
    pub fn params_buffer(&self) -> &VulkanBuffer {
        &self.params_buffer
    }

    #[must_use]
    pub const fn params(&self) -> &ExternalTextureParams {
        &self.params
    }
}

impl VulkanCommandEncoder {
    /// Copies a sub-region between two Vulkan textures (`vkCmdCopyImage`) with automatic
    /// `TRANSFER_SRC_OPTIMAL` / `TRANSFER_DST_OPTIMAL` transitions.
    #[allow(clippy::too_many_arguments)]
    pub fn copy_texture_to_texture(
        &mut self,
        src: &VulkanTexture,
        src_mip: u32,
        src_origin: Origin3d,
        src_aspect: TextureAspect,
        dst: &VulkanTexture,
        dst_mip: u32,
        dst_origin: Origin3d,
        dst_aspect: TextureAspect,
        extent: Extent3d,
    ) -> Result<(), VulkanError> {
        check_same_device(&self.shared, &src.inner.shared)?;
        check_same_device(&self.shared, &dst.inner.shared)?;
        if !src.usage().contains(TextureUsages::COPY_SRC) {
            return Err(VulkanError::InvalidArgument("copy_texture_to_texture source lacks COPY_SRC"));
        }
        if !dst.usage().contains(TextureUsages::COPY_DST) {
            return Err(VulkanError::InvalidArgument("copy_texture_to_texture destination lacks COPY_DST"));
        }
        if src.sample_count() != dst.sample_count() {
            return Err(VulkanError::InvalidArgument("copy_texture_to_texture sample counts differ"));
        }
        if src.format().remove_srgb_suffix() != dst.format().remove_srgb_suffix() {
            return Err(VulkanError::InvalidArgument("copy_texture_to_texture formats are incompatible"));
        }
        if src_mip >= src.mip_level_count() || dst_mip >= dst.mip_level_count() {
            return Err(VulkanError::InvalidArgument("copy mip_level out of bounds"));
        }
        if extent.width == 0 || extent.height == 0 || extent.depth_or_array_layers == 0 {
            return Ok(());
        }
        let (bw, bh) = src.format().block_dimensions();
        if !src_origin.x.is_multiple_of(bw)
            || !src_origin.y.is_multiple_of(bh)
            || !dst_origin.x.is_multiple_of(bw)
            || !dst_origin.y.is_multiple_of(bh)
            || !extent.width.is_multiple_of(bw)
            || !extent.height.is_multiple_of(bh)
        {
            return Err(VulkanError::InvalidArgument("copy_texture_to_texture origin/extent not block-aligned"));
        }
        let src_mip_ext = src.extent().mip_level_size(src_mip, src.inner.dimension);
        let dst_mip_ext = dst.extent().mip_level_size(dst_mip, dst.inner.dimension);
        let src_is_3d = src.inner.dimension == TextureDimension::D3;
        let dst_is_3d = dst.inner.dimension == TextureDimension::D3;
        let slices = extent.depth_or_array_layers;
        let src_z_limit = if src_is_3d { src_mip_ext.depth_or_array_layers } else { src.array_layer_count() };
        let dst_z_limit = if dst_is_3d { dst_mip_ext.depth_or_array_layers } else { dst.array_layer_count() };
        if src_origin.x.checked_add(extent.width).is_none_or(|e| e > src_mip_ext.width)
            || src_origin.y.checked_add(extent.height).is_none_or(|e| e > src_mip_ext.height)
            || src_origin.z.checked_add(slices).is_none_or(|e| e > src_z_limit)
            || dst_origin.x.checked_add(extent.width).is_none_or(|e| e > dst_mip_ext.width)
            || dst_origin.y.checked_add(extent.height).is_none_or(|e| e > dst_mip_ext.height)
            || dst_origin.z.checked_add(slices).is_none_or(|e| e > dst_z_limit)
        {
            return Err(VulkanError::InvalidArgument("copy_texture_to_texture region out of bounds"));
        }
        if Arc::ptr_eq(&src.inner, &dst.inner) && src_mip == dst_mip {
            let z_overlap = src_origin.z < dst_origin.z.saturating_add(slices)
                && dst_origin.z < src_origin.z.saturating_add(slices);
            if z_overlap {
                return Err(VulkanError::InvalidArgument("copy_texture_to_texture overlapping copy on same subresource"));
            }
        }
        let same_3d_subresource = Arc::ptr_eq(&src.inner, &dst.inner) && src_mip == dst_mip && src_is_3d;
        let src_base_layer = if src_is_3d { 0 } else { src_origin.z };
        let dst_base_layer = if dst_is_3d { 0 } else { dst_origin.z };
        let src_layer_count = if src_is_3d { 1 } else { slices };
        let dst_layer_count = if dst_is_3d { 1 } else { slices };
        self.flush_pending_transfer_barrier();

        let (src_layout, dst_layout) = if same_3d_subresource {
            self.transition_subresources(src, src_mip, 1, 0, 1, state_for_layout(vk::ImageLayout::GENERAL));
            (vk::ImageLayout::GENERAL, vk::ImageLayout::GENERAL)
        } else {
            self.transition_subresources(
                src, src_mip, 1, src_base_layer, src_layer_count,
                state_for_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL),
            );
            let full_dst = !Arc::ptr_eq(&src.inner, &dst.inner)
                && is_full_texture_copy_overwrite(src.format(), src_aspect, CopyTextureMeta::from_texture(dst), dst_mip, dst_origin, extent, dst_aspect);
            self.transition_subresources_overwrite(
                dst, dst_mip, 1, dst_base_layer, dst_layer_count,
                state_for_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL), full_dst,
            );
            (vk::ImageLayout::TRANSFER_SRC_OPTIMAL, vk::ImageLayout::TRANSFER_DST_OPTIMAL)
        };

        let region = vk::ImageCopy {
            src_subresource: vk::ImageSubresourceLayers {
                aspect_mask: super::texture_aspect_flags(src.format(), src_aspect),
                mip_level: src_mip,
                base_array_layer: src_base_layer,
                layer_count: src_layer_count,
            },
            src_offset: vk::Offset3D {
                x: src_origin.x as i32,
                y: src_origin.y as i32,
                z: if src_is_3d { src_origin.z as i32 } else { 0 },
            },
            dst_subresource: vk::ImageSubresourceLayers {
                aspect_mask: super::texture_aspect_flags(dst.format(), dst_aspect),
                mip_level: dst_mip,
                base_array_layer: dst_base_layer,
                layer_count: dst_layer_count,
            },
            dst_offset: vk::Offset3D {
                x: dst_origin.x as i32,
                y: dst_origin.y as i32,
                z: if dst_is_3d { dst_origin.z as i32 } else { 0 },
            },
            extent: vk::Extent3D {
                width: extent.width,
                height: extent.height,
                depth: if src_is_3d || dst_is_3d { slices } else { 1 },
            },
        };

        // SAFETY: `src` and `dst` are validated, transitioned, and retained in `self.uses`.
        unsafe {
            self.shared.raw.cmd_copy_image(
                self.active,
                src.raw(),
                src_layout,
                dst.raw(),
                dst_layout,
                &[region],
            );
        }
        if !same_3d_subresource {
            if let Some(layout) = src.post_write_shader_layout() {
                self.transition_subresources(src, src_mip, 1, src_base_layer, src_layer_count, state_for_layout(layout));
            }
        }
        if let Some(layout) = dst.post_write_shader_layout() {
            self.transition_subresources(dst, dst_mip, 1, dst_base_layer, dst_layer_count, state_for_layout(layout));
        } else {
            self.emit_transfer_write_barrier();
        }
        self.uses.textures.push(src.clone());
        self.uses.textures.push(dst.clone());
        self.record_cmd(2);
        Ok(())
    }

    /// Zero-fills a 4-byte-aligned subrange of `buffer` (`vkCmdFillBuffer`).
    pub fn clear_buffer(
        &mut self,
        buffer: &VulkanBuffer,
        offset: u64,
        size: Option<u64>,
    ) -> Result<(), VulkanError> {
        check_same_device(&self.shared, &buffer.inner.shared)?;
        validate::validate_clear_buffer_usage(buffer.usage())?;
        let len = size.unwrap_or_else(|| buffer.size().saturating_sub(offset));
        validate_buffer_span(buffer.size(), offset, len)?;
        if !offset.is_multiple_of(4) || !len.is_multiple_of(4) {
            return Err(VulkanError::InvalidArgument(
                "clear_buffer offset and size must be 4-byte aligned",
            ));
        }
        if len == 0 {
            return Ok(());
        }
        let dst_span = BufferSpan::new(buffer.raw(), offset, offset + len);
        self.prepare_buffer_transfer(BufferSpan::empty(), dst_span, buffer);
        // SAFETY: `buffer` is bounds-checked, 4-byte aligned, and retained.
        unsafe {
            self.shared.raw.cmd_fill_buffer(self.active, buffer.raw(), offset, len, 0);
        }
        self.uses.buffers.push(buffer.clone());
        self.record_cmd(1);
        self.finish_buffer_copy(None, BufferSpan::empty(), buffer, dst_span);
        Ok(())
    }

    /// Zero-clears subresources of `texture` (`vkCmdClearColorImage` / `vkCmdClearDepthStencilImage`).
    pub fn clear_texture(
        &mut self,
        texture: &VulkanTexture,
        range: &ImageSubresourceRange,
    ) -> Result<(), VulkanError> {
        check_same_device(&self.shared, &texture.inner.shared)?;
        let is_owned = matches!(texture.inner.memory, TextureMemoryKind::Owned(_));
        let Some(vk_range) = validate::validate_clear_texture(
            texture.format(), texture.sample_count(), texture.usage(), is_owned,
            texture.mip_level_count(), texture.array_layer_count(), range,
        )? else {
            return Ok(());
        };
        let (mip_count, layer_count) = (vk_range.level_count, vk_range.layer_count);
        self.flush_pending_transfer_barrier();
        let full_clear = is_full_texture_clear_range(
            CopyTextureMeta::from_texture(texture),
            range.base_mip_level, mip_count, range.base_array_layer, layer_count, range.aspect,
        );
        self.transition_subresources_overwrite(
            texture, range.base_mip_level, mip_count, range.base_array_layer, layer_count,
            state_for_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL), full_clear,
        );
        if texture.format().is_depth_stencil_format() {
            let val = vk::ClearDepthStencilValue { depth: 0.0, stencil: 0 };
            // SAFETY: depth/stencil image transitioned to `TRANSFER_DST_OPTIMAL` and retained.
            unsafe {
                self.shared.raw.cmd_clear_depth_stencil_image(
                    self.active,
                    texture.raw(),
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &val,
                    &[vk_range],
                );
            }
        } else {
            let val = vk::ClearColorValue { float32: [0.0; 4] };
            // SAFETY: color image transitioned to `TRANSFER_DST_OPTIMAL` and retained.
            unsafe {
                self.shared.raw.cmd_clear_color_image(
                    self.active,
                    texture.raw(),
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &val,
                    &[vk_range],
                );
            }
        }
        if let Some(layout) = texture.post_write_shader_layout() {
            self.transition_subresources(texture, range.base_mip_level, mip_count, range.base_array_layer, layer_count, state_for_layout(layout));
        } else {
            self.emit_transfer_write_barrier();
        }
        self.uses.textures.push(texture.clone());
        self.record_cmd(2);
        Ok(())
    }

    /// Resets a contiguous range of queries outside a render pass (`vkCmdResetQueryPool`).
    pub fn reset_query_set(
        &mut self,
        query_set: &VulkanQuerySet,
        range: Range<u32>,
    ) -> Result<(), VulkanError> {
        check_same_device(&self.shared, &query_set.inner.shared)?;
        let count = validate::validate_query_range(&range, query_set.count())?;
        if count == 0 {
            return Ok(());
        }
        self.flush_pending_transfer_barrier();
        // SAFETY: `query_set` is valid on `self.shared.raw` and reset outside a render pass.
        unsafe {
            self.shared
                .raw
                .cmd_reset_query_pool(self.active, query_set.raw(), range.start, count);
        }
        self.record_query_reset(query_set, range);
        self.uses.query_sets.push(query_set.clone());
        self.record_cmd(1);
        Ok(())
    }

    /// Resets and writes a single GPU timestamp into `query_set[query_index]`.
    pub fn write_timestamp(
        &mut self,
        query_set: &VulkanQuerySet,
        query_index: u32,
    ) -> Result<(), VulkanError> {
        check_same_device(&self.shared, &query_set.inner.shared)?;
        validate::validate_timestamp_write(
            query_set.query_type(),
            query_set.count(),
            query_index,
            self.shared.features,
        )?;
        self.flush_pending_transfer_barrier();
        // SAFETY: `query_set` is a timestamp pool on `self.shared.raw` with `query_index` in bounds,
        // timestamp queries are supported by `self.shared.features`, and `query_set` is retained.
        unsafe {
            self.shared
                .raw
                .cmd_reset_query_pool(self.active, query_set.raw(), query_index, 1);
            self.shared.raw.cmd_write_timestamp(
                self.active,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                query_set.raw(),
                query_index,
            );
        }
        self.record_query_write(query_set, query_index);
        self.uses.query_sets.push(query_set.clone());
        self.record_cmd(2);
        Ok(())
    }

    /// Resolves `query_range` results (64-bit little-endian u64 per query) into `destination`.
    pub fn resolve_query_set(
        &mut self,
        query_set: &VulkanQuerySet,
        query_range: Range<u32>,
        destination: &VulkanBuffer,
        destination_offset: u64,
    ) -> Result<(), VulkanError> {
        check_same_device(&self.shared, &query_set.inner.shared)?;
        check_same_device(&self.shared, &destination.inner.shared)?;
        if !destination.usage().contains(BufferUsages::QUERY_RESOLVE) {
            return Err(VulkanError::InvalidArgument(
                "resolve_query_set destination buffer lacks QUERY_RESOLVE usage",
            ));
        }
        if !destination_offset.is_multiple_of(QUERY_RESOLVE_BUFFER_ALIGNMENT) {
            return Err(VulkanError::InvalidArgument(
                "resolve_query_set destination_offset must be 256-byte aligned",
            ));
        }
        let count = validate::validate_query_range(&query_range, query_set.count())?;
        let byte_size = u64::from(count).saturating_mul(8);
        validate_buffer_span(destination.size(), destination_offset, byte_size)?;
        if count == 0 {
            return Ok(());
        }
        if !self.is_query_range_written(query_set, &query_range) {
            return Err(VulkanError::InvalidArgument(
                "resolve_query_set cannot resolve unwritten queries (would stall WAIT)",
            ));
        }
        self.flush_pending_transfer_barrier();
        self.ensure_pre_transfer_buffer_barrier(destination);
        // SAFETY: `query_set` and `destination` are validated and retained.
        unsafe {
            self.shared.raw.cmd_copy_query_pool_results(
                self.active,
                query_set.raw(),
                query_range.start,
                count,
                destination.raw(),
                destination_offset,
                8,
                vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT,
            );
        }
        self.note_buffer_access(destination, super::buffer_hazard::ACCESS_TRANSFER | super::buffer_hazard::ACCESS_TRANSFER_WRITE, false);
        self.emit_transfer_write_barrier();
        self.uses.query_sets.push(query_set.clone());
        self.uses.buffers.push(destination.clone());
        self.record_cmd(2);
        Ok(())
    }

    /// Schedules a buffer map callback to fire once the enclosing submission finishes.
    pub fn map_buffer_on_submit(
        &mut self,
        buffer: &VulkanBuffer,
        mode: MapMode,
        range: Range<u64>,
        callback: Box<dyn FnOnce(Result<(), crate::types::BufferAsyncError>) + Send + Sync + 'static>,
    ) {
        self.uses.deferred_maps.push((buffer.clone(), mode, range, callback));
    }

    /// Schedules a work-done callback to fire once the enclosing submission finishes.
    pub fn on_submitted_work_done(&mut self, callback: impl FnOnce() + Send + Sync + 'static) {
        self.uses.work_done.push(Box::new(callback));
    }

    /// Typed raw Vulkan command-buffer escape hatch for dmabuf / `AHardwareBuffer` interop.
    ///
    /// # Safety
    /// Any Vulkan handles referenced by `f` must belong to this device and stay alive until the
    /// submitted command buffer finishes executing on the GPU.
    pub unsafe fn with_raw_vk_cmd<R>(
        &mut self,
        f: impl FnOnce(&vk::Device, vk::CommandBuffer) -> R,
    ) -> R {
        self.flush_pending_transfer_barrier();
        self.pre_transfer.reset();
        self.uses.mark_raw_vk_cmd();
        self.record_cmd(1);
        f(&self.shared.raw, self.active)
    }
}

fn push_immediates_checked(
    encoder: &mut VulkanCommandEncoder,
    offset: u32,
    data: &[u8],
) -> Result<(), VulkanError> {
    let Some(pl) = encoder.pass_binds.active_layout().cloned() else {
        return Err(VulkanError::InvalidArgument("pipeline must be bound before set_immediates"));
    };
    let len = u32::try_from(data.len())
        .map_err(|_| VulkanError::InvalidArgument("set_immediates data length overflow"))?;
    let Some(stages) = validate::resolve_push_constant_stages(
        &pl.push_ranges, offset, len, encoder.shared.limits.max_immediate_size,
    )? else {
        return Ok(());
    };
    if encoder.pass_binds.needs_push_constants_zero(&pl) {
        let zeros = [0u8; 256];
        for range in &pl.push_ranges {
            let mut pos = range.offset;
            let end = range.offset.saturating_add(range.size);
            while pos < end {
                let chunk = ((end - pos) as usize).min(zeros.len());
                // SAFETY: `pl.raw()` is live and `pos..pos + chunk` is a 4-byte-aligned subrange of `range`.
                unsafe { encoder.shared.raw.cmd_push_constants(encoder.active, pl.raw(), range.stage_flags, pos, &zeros[..chunk]) };
                encoder.record_cmd(1);
                pos += chunk as u32;
            }
        }
    }
    // SAFETY: `pl.raw()` is live and `data` is bounds-checked and stage-matched against `pl.push_ranges`.
    unsafe { encoder.shared.raw.cmd_push_constants(encoder.active, pl.raw(), stages, offset, data) };
    encoder.pass_binds.note_push_constants(&pl);
    encoder.record_cmd(1);
    Ok(())
}

impl VulkanRenderPass<'_> {
    /// Updates push constants (`vkCmdPushConstants`) on the currently bound graphics pipeline.
    pub fn set_immediates(&mut self, offset: u32, data: &[u8]) -> Result<(), VulkanError> {
        push_immediates_checked(self.encoder, offset, data)
    }

    pub fn draw_indirect(&mut self, buffer: &VulkanBuffer, offset: u64) -> Result<(), VulkanError> {
        check_same_device(&self.encoder.shared, &buffer.inner.shared)?;
        validate::validate_indirect_buffer(buffer.usage(), buffer.size(), offset, 16)?;
        super::pass_state::flush_graphics(self.encoder)?;
        // SAFETY: `buffer` is bounds-checked and retained in `self.encoder.uses`.
        unsafe {
            self.encoder
                .shared
                .raw
                .cmd_draw_indirect(self.encoder.active, buffer.raw(), offset, 1, 16);
        }
        self.encoder.note_buffer_access(buffer, super::buffer_hazard::ACCESS_DRAW_INDIRECT, false);
        self.encoder.uses.buffers.push(buffer.clone());
        self.encoder.record_cmd(1);
        Ok(())
    }

    pub fn draw_indexed_indirect(
        &mut self,
        buffer: &VulkanBuffer,
        offset: u64,
    ) -> Result<(), VulkanError> {
        check_same_device(&self.encoder.shared, &buffer.inner.shared)?;
        validate::validate_indirect_buffer(buffer.usage(), buffer.size(), offset, 20)?;
        self.encoder.pass_binds.validate_index_buffer()?;
        super::pass_state::flush_graphics(self.encoder)?;
        // SAFETY: `buffer` is bounds-checked and retained in `self.encoder.uses`.
        unsafe {
            self.encoder.shared.raw.cmd_draw_indexed_indirect(
                self.encoder.active,
                buffer.raw(),
                offset,
                1,
                20,
            );
        }
        self.encoder.note_buffer_access(buffer, super::buffer_hazard::ACCESS_DRAW_INDIRECT, false);
        self.encoder.uses.buffers.push(buffer.clone());
        self.encoder.record_cmd(1);
        Ok(())
    }

    pub fn begin_occlusion_query(&mut self, query_index: u32) -> Result<(), VulkanError> {
        let Some(qs) = self.occlusion_query_set.as_ref() else {
            return Err(VulkanError::InvalidArgument(
                "render pass has no occlusion_query_set",
            ));
        };
        check_same_device(&self.encoder.shared, &qs.inner.shared)?;
        if !matches!(qs.query_type(), QueryType::Occlusion) {
            return Err(VulkanError::InvalidArgument(
                "begin_occlusion_query requires a QueryType::Occlusion query set",
            ));
        }
        if query_index >= qs.count() {
            return Err(VulkanError::InvalidArgument("occlusion query_index out of bounds"));
        }
        if self.active_occlusion_query.is_some() {
            return Err(VulkanError::InvalidArgument(
                "occlusion query is already active in this render pass",
            ));
        }
        let qs_clone = qs.clone();
        if self.encoder.is_query_range_written(&qs_clone, &(query_index..query_index + 1)) {
            return Err(VulkanError::InvalidArgument(
                "occlusion query slot was already written and must be reset before reuse",
            ));
        }
        // SAFETY: `qs` belongs to `self.encoder.shared`, is an in-bounds unwritten occlusion query
        // reset before the render pass, and is retained in `self.encoder.uses`.
        unsafe {
            self.encoder.shared.raw.cmd_begin_query(
                self.encoder.active,
                qs.raw(),
                query_index,
                vk::QueryControlFlags::empty(),
            );
        }
        self.encoder.record_query_write(&qs_clone, query_index);
        self.encoder.uses.query_sets.push(qs_clone);
        self.active_occlusion_query = Some(query_index);
        self.encoder.record_cmd(1);
        Ok(())
    }

    pub fn end_occlusion_query(&mut self) -> Result<(), VulkanError> {
        let (Some(qs), Some(index)) = (
            self.occlusion_query_set.as_ref(),
            self.active_occlusion_query.take(),
        ) else {
            return Err(VulkanError::InvalidArgument("no active occlusion query"));
        };
        // SAFETY: closes the query opened by `begin_occlusion_query`.
        unsafe {
            self.encoder
                .shared
                .raw
                .cmd_end_query(self.encoder.active, qs.raw(), index);
        }
        self.encoder.record_cmd(1);
        Ok(())
    }
}

impl VulkanComputePass<'_> {
    /// Updates push constants (`vkCmdPushConstants`) on the currently bound compute pipeline.
    pub fn set_immediates(&mut self, offset: u32, data: &[u8]) -> Result<(), VulkanError> {
        push_immediates_checked(self.encoder, offset, data)
    }

    pub fn dispatch_workgroups_indirect(
        &mut self,
        buffer: &VulkanBuffer,
        offset: u64,
    ) -> Result<(), VulkanError> {
        check_same_device(&self.encoder.shared, &buffer.inner.shared)?;
        validate::validate_indirect_buffer(buffer.usage(), buffer.size(), offset, 12)?;
        super::pass_state::flush_compute(self.encoder)?;
        // SAFETY: `buffer` is bounds-checked and retained.
        unsafe {
            self.encoder
                .shared
                .raw
                .cmd_dispatch_indirect(self.encoder.active, buffer.raw(), offset);
        }
        self.encoder.note_buffer_access(buffer, super::buffer_hazard::ACCESS_DRAW_INDIRECT, false);
        self.encoder.emit_compute_write_barrier();
        self.encoder.uses.buffers.push(buffer.clone());
        self.encoder.record_cmd(2);
        Ok(())
    }
}