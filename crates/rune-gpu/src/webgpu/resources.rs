//! WebGPU buffers (with cached `getMappedRange` backing, live-view tracking, `WriteOnly` slicing,
//! and built-in deferred `.destroy()`), textures, views, samplers, query sets, external textures,
//! bounded zero-copy `write_buffer` / `write_texture`, and external image uploads.

use core::cell::{Cell, RefCell};
use core::fmt;
use core::ops::{Deref, DerefMut, RangeBounds};
use std::rc::Rc;

use js_sys::{Array, Object, Uint8Array};
use rune_core::web_promise::{JsFuture, spawn_local};
use wasm_bindgen::prelude::*;

use crate::types::{
    BufferAddress, BufferAsyncError, BufferDescriptor, BufferSize, BufferUsages,
    CopyExternalImageDestInfo, Extent3d, ExternalTextureDescriptor, Label, MapMode, MapRangeError,
    Origin3d, QuerySetDescriptor, SamplerDescriptor, SubmissionIndex,
    TexelCopyBufferLayout, TexelCopyTextureInfo, TextureAspect, TextureDescriptor,
    TextureDimension, TextureFormat, TextureUsages, TextureViewDescriptor,
};

use super::bindings::{
    GpuBuffer, GpuDevice, GpuExternalTexture, GpuQuerySet, GpuQueue, GpuSampler, GpuTexture,
    GpuTextureView,
    build_extent_3d, build_origin_2d, build_origin_3d, console_warn, hot, js_error_message, js_obj,
    set_atom,
    set_bool, set_cached_str, set_f64, set_label, set_prop, set_u32, wasm_memory_buffer,
};
use super::cache::{Atom, texture_aspect_atom, with_atom, with_cached_str};
use super::command::WebGpuCommandBuffer;
use super::device::WebGpuDevice;
use super::pipeline::{BindingResource, BufferBinding};
use super::staged_write::{
    STAGED_WRITE_CHUNK_BYTES, for_each_packed_chunk, staged_texture_write_layout,
};
use super::{
    RetainableBuffer, address_mode_to_webgpu, clear_retained_scratch, compare_function_to_webgpu,
    filter_mode_to_webgpu, merge_retained_scratch, mipmap_filter_mode_to_webgpu,
    pop_retained_scratch, predefined_color_space_to_webgpu, query_type_to_webgpu,
    recycle_retained_scratch, texture_dimension_to_webgpu, texture_format_to_webgpu,
    texture_view_dimension_to_webgpu,
};

mod mapped;

pub use mapped::{WebGpuBufferSlice, WebGpuBufferView, WebGpuBufferViewMut};
pub(crate) use mapped::clamp_buffer_range;
use mapped::{MapTracking, MappedSession, clear_map_scratch_pool};
pub use super::external::{CopyExternalImageSourceInfo, ExternalImageSource};

pub(crate) struct BufferInner {
    pub(crate) raw: GpuBuffer,
    size: BufferAddress,
    usage: BufferUsages,
    in_use: Cell<u32>,
    pub(super) last_retained_encoder: Cell<u64>,
    pending_destroy: Cell<bool>,
    destroyed: Cell<bool>,
    map: RefCell<MapTracking>,
}

impl BufferInner {
    fn destroy_now(&self) { if !self.destroyed.replace(true) { self.map.borrow_mut().session = None; self.raw.destroy(); } }

    pub(crate) fn acquire_use(&self) { self.in_use.set(self.in_use.get().saturating_add(1)); }

    pub(crate) fn release_use(&self) {
        let next = self.in_use.get().saturating_sub(1);
        self.in_use.set(next);
        if next == 0 && self.pending_destroy.get() {
            self.destroy_now();
        }
    }
}

/// Concrete browser `GPUBuffer` handle with cached `getMappedRange` backing and deferred `.destroy()`.
#[derive(Clone)]
pub struct WebGpuBuffer {
    pub(crate) inner: Rc<BufferInner>,
}

impl fmt::Debug for WebGpuBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebGpuBuffer")
            .field("size", &self.inner.size)
            .field("usage", &self.inner.usage)
            .field("in_use", &self.inner.in_use.get())
            .finish()
    }
}

impl PartialEq for WebGpuBuffer { fn eq(&self, other: &Self) -> bool { Rc::ptr_eq(&self.inner, &other.inner) } }
impl Eq for WebGpuBuffer {}
impl core::hash::Hash for WebGpuBuffer { fn hash<H: core::hash::Hasher>(&self, state: &mut H) { Rc::as_ptr(&self.inner).hash(state); } }

impl WebGpuBuffer {
    #[inline] pub(crate) fn raw(&self) -> &GpuBuffer { &self.inner.raw }
    #[inline] #[must_use] pub fn size(&self) -> BufferAddress { self.inner.size }
    #[inline] #[must_use] pub fn usage(&self) -> BufferUsages { self.inner.usage }

    #[inline] #[must_use] pub fn as_entire_buffer_binding(&self) -> BufferBinding<'_> { BufferBinding { buffer: self, offset: 0, size: None } }

    #[inline] #[must_use] pub fn as_entire_binding(&self) -> BindingResource<'_> { BindingResource::Buffer(self.as_entire_buffer_binding()) }

    #[must_use] pub fn slice<S: RangeBounds<BufferAddress>>(&self, bounds: S) -> WebGpuBufferSlice<'_> {
        let (offset, size) = clamp_buffer_range(bounds, self.inner.size);
        WebGpuBufferSlice::new(self, offset, size)
    }

    pub fn map_async(&self, mode: MapMode, bounds: impl RangeBounds<BufferAddress>, callback: impl FnOnce(Result<(), BufferAsyncError>) + 'static) { self.slice(bounds).map_async(mode, callback); }

    pub fn get_mapped_range<S: RangeBounds<BufferAddress>>(&self, bounds: S) -> Result<WebGpuBufferView, MapRangeError> { self.slice(bounds).get_mapped_range() }

    pub fn get_mapped_range_mut<S: RangeBounds<BufferAddress>>(&self, bounds: S) -> Result<WebGpuBufferViewMut, MapRangeError> { self.slice(bounds).get_mapped_range_mut() }

    /// Unmaps the buffer after verifying zero live [`WebGpuBufferView`] / [`WebGpuBufferViewMut`]
    /// views remain open, matching `wgpu::Buffer::unmap`.
    pub fn unmap(&self) {
        {
            let mut tracking = self.inner.map.borrow_mut();
            assert_eq!(
                tracking.active_views, 0,
                "cannot call Buffer::unmap() while a BufferView/BufferViewMut is still live"
            );
            tracking.session = None;
        }
        self.inner.raw.unmap();
    }

    /// Destroys the underlying `GPUBuffer`, automatically deferring `.destroy()` until any active
    /// encoder or in-flight submission referencing this buffer retires on `onSubmittedWorkDone()`.
    pub fn destroy(&self) { if self.inner.in_use.get() == 0 { self.inner.destroy_now(); } else { self.inner.pending_destroy.set(true); } }

    pub(crate) fn acquire_use(&self) { self.inner.acquire_use(); }
    pub(crate) fn release_use(&self) { self.inner.release_use(); }
}

impl RetainableBuffer for WebGpuBuffer {
    #[inline] fn last_retained_encoder(&self) -> u64 { self.inner.last_retained_encoder.get() }
    #[inline] fn set_last_retained_encoder(&self, id: u64) { self.inner.last_retained_encoder.set(id); }
    #[inline] fn acquire_use(&self) { WebGpuBuffer::acquire_use(self); }
    #[inline] fn release_use(&self) { WebGpuBuffer::release_use(self); }
}

/// Staging write view returned by [`WebGpuQueue::write_buffer_with`].
pub struct QueueWriteBufferView<'a> {
    queue: &'a WebGpuQueue,
    buffer: WebGpuBuffer,
    offset: BufferAddress,
    data: Vec<u8>,
}
impl Deref for QueueWriteBufferView<'_> { type Target = [u8]; #[inline] fn deref(&self) -> &[u8] { &self.data } }
impl DerefMut for QueueWriteBufferView<'_> { #[inline] fn deref_mut(&mut self) -> &mut [u8] { &mut self.data } }
impl Drop for QueueWriteBufferView<'_> { fn drop(&mut self) { let data = core::mem::take(&mut self.data); self.queue.write_buffer(&self.buffer, self.offset, &data); recycle_write_scratch(&self.queue.inner.write_scratch, &self.queue.inner.retained_pool_closed, data); } }

struct TextureInner {
    raw: GpuTexture,
    size: Extent3d,
    mip_level_count: u32,
    sample_count: u32,
    dimension: TextureDimension,
    format: TextureFormat,
    usage: TextureUsages,
    owns_raw: bool,
}

/// Concrete browser `GPUTexture` handle.
#[derive(Clone)]
pub struct WebGpuTexture { inner: Rc<TextureInner> }

impl fmt::Debug for WebGpuTexture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebGpuTexture")
            .field("size", &self.inner.size)
            .field("format", &self.inner.format)
            .field("mip_level_count", &self.inner.mip_level_count)
            .finish()
    }
}
impl PartialEq for WebGpuTexture { fn eq(&self, other: &Self) -> bool { Rc::ptr_eq(&self.inner, &other.inner) } }
impl Eq for WebGpuTexture {}
impl core::hash::Hash for WebGpuTexture { fn hash<H: core::hash::Hasher>(&self, state: &mut H) { Rc::as_ptr(&self.inner).hash(state); } }

impl WebGpuTexture {
    pub(crate) fn from_raw(
        raw: GpuTexture,
        fallback_format: TextureFormat,
        fallback_usage: TextureUsages,
    ) -> Self {
        let size = Extent3d {
            width: raw.width(),
            height: raw.height(),
            depth_or_array_layers: 1,
        };
        Self {
            inner: Rc::new(TextureInner {
                raw,
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: fallback_format,
                usage: fallback_usage,
                owns_raw: true,
            }),
        }
    }

    /// Wraps an externally owned browser `GPUTexture` JS object matching `desc` without taking
    /// teardown ownership (calling [`Self::destroy`] is a no-op). Returns `None` if `value` is not
    /// a JS object.
    #[must_use]
    pub fn from_js_value(
        value: JsValue,
        desc: &TextureDescriptor<Label<'_>, &[TextureFormat]>,
    ) -> Option<Self> {
        if !value.is_object() {
            return None;
        }
        let raw: GpuTexture = value.unchecked_into();
        Some(Self {
            inner: Rc::new(TextureInner {
                raw,
                size: desc.size,
                mip_level_count: desc.mip_level_count.max(1),
                sample_count: desc.sample_count.max(1),
                dimension: desc.dimension,
                format: desc.format,
                usage: desc.usage,
                owns_raw: false,
            }),
        })
    }

    /// Borrows the underlying browser `GPUTexture` JS object.
    #[inline] #[must_use] pub fn as_js_value(&self) -> &JsValue { self.inner.raw.as_ref() }
    #[inline] pub(crate) fn raw(&self) -> &GpuTexture { &self.inner.raw }

    #[must_use] pub fn create_view(&self, desc: &TextureViewDescriptor<Label<'_>>) -> WebGpuTextureView {
        let aspect_atom = texture_aspect_atom(desc.aspect);
        let all_extra_default = desc.label.is_none()
            && desc.dimension.is_none()
            && desc.usage.is_none()
            && aspect_atom == Atom::All
            && desc.base_mip_level == 0
            && desc.mip_level_count.is_none()
            && desc.base_array_layer == 0
            && desc.array_layer_count.is_none();

        let raw = if all_extra_default {
            match desc.format.and_then(texture_format_to_webgpu) {
                None => self.inner.raw.create_view_empty(),
                Some(fmt) => with_cached_str(fmt, |v| hot::create_view_format(&self.inner.raw, v)),
            }
        } else {
            let obj = js_obj();
            set_label(&obj, desc.label);
            if let Some(fmt) = desc.format.and_then(texture_format_to_webgpu) {
                set_cached_str(&obj, Atom::Format, fmt);
            }
            if let Some(dim) = desc.dimension {
                set_cached_str(&obj, Atom::Dimension, texture_view_dimension_to_webgpu(dim));
            }
            if let Some(usage) = desc.usage {
                set_u32(&obj, Atom::Usage, usage.bits());
            }
            if aspect_atom != Atom::All {
                set_atom(&obj, Atom::Aspect, aspect_atom);
            }
            if desc.base_mip_level != 0 {
                set_u32(&obj, Atom::BaseMipLevel, desc.base_mip_level);
            }
            if let Some(mips) = desc.mip_level_count {
                set_u32(&obj, Atom::MipLevelCount, mips);
            }
            if desc.base_array_layer != 0 {
                set_u32(&obj, Atom::BaseArrayLayer, desc.base_array_layer);
            }
            if let Some(layers) = desc.array_layer_count {
                set_u32(&obj, Atom::ArrayLayerCount, layers);
            }
            self.inner.raw.create_view_with_descriptor(&obj)
        };
        WebGpuTextureView { raw: Rc::new(raw), texture: self.clone(), format: desc.format.unwrap_or(self.inner.format) }
    }

    #[inline] pub fn destroy(&self) { if self.inner.owns_raw { self.inner.raw.destroy(); } }
    #[inline] #[must_use] pub fn size(&self) -> Extent3d { self.inner.size }
    #[inline] #[must_use] pub fn width(&self) -> u32 { self.inner.size.width }
    #[inline] #[must_use] pub fn height(&self) -> u32 { self.inner.size.height }
    #[inline] #[must_use] pub fn depth_or_array_layers(&self) -> u32 { self.inner.size.depth_or_array_layers }
    #[inline] #[must_use] pub fn mip_level_count(&self) -> u32 { self.inner.mip_level_count }
    #[inline] #[must_use] pub fn sample_count(&self) -> u32 { self.inner.sample_count }
    #[inline] #[must_use] pub fn dimension(&self) -> TextureDimension { self.inner.dimension }
    #[inline] #[must_use] pub fn format(&self) -> TextureFormat { self.inner.format }
    #[inline] #[must_use] pub fn usage(&self) -> TextureUsages { self.inner.usage }
    #[must_use] pub fn as_image_copy(&self) -> TexelCopyTextureInfo<&Self> { TexelCopyTextureInfo { texture: self, mip_level: 0, origin: Origin3d::ZERO, aspect: TextureAspect::All } }
}

#[derive(Clone, Debug)]
pub struct WebGpuTextureView { pub(crate) raw: Rc<GpuTextureView>, texture: WebGpuTexture, format: TextureFormat }
impl PartialEq for WebGpuTextureView { fn eq(&self, o: &Self) -> bool { Rc::ptr_eq(&self.raw, &o.raw) } }
impl Eq for WebGpuTextureView {}
impl WebGpuTextureView {
    #[inline] pub(crate) fn raw(&self) -> &GpuTextureView { &self.raw }
    #[inline] pub(crate) fn format(&self) -> TextureFormat { self.format }
    #[inline] #[must_use] pub fn texture(&self) -> &WebGpuTexture { &self.texture }
}

#[derive(Clone, Debug)]
pub struct WebGpuSampler { pub(crate) raw: Rc<GpuSampler> }
impl PartialEq for WebGpuSampler { fn eq(&self, o: &Self) -> bool { Rc::ptr_eq(&self.raw, &o.raw) } }
impl Eq for WebGpuSampler {}
impl WebGpuSampler {
    #[inline] pub(crate) fn raw(&self) -> &GpuSampler { &self.raw }
}

#[derive(Clone, Debug)]
pub struct WebGpuQuerySet { pub(crate) raw: Rc<GpuQuerySet> }
impl PartialEq for WebGpuQuerySet { fn eq(&self, o: &Self) -> bool { Rc::ptr_eq(&self.raw, &o.raw) } }
impl Eq for WebGpuQuerySet {}
impl WebGpuQuerySet {
    #[inline] pub(crate) fn raw(&self) -> &GpuQuerySet { &self.raw }
    #[inline] pub fn destroy(&self) { self.raw.destroy(); }
}

#[derive(Clone, Debug)]
pub struct WebGpuExternalTexture { pub(crate) raw: Rc<GpuExternalTexture> }
impl WebGpuExternalTexture { pub fn destroy(&self) {} }
impl WebGpuExternalTexture {
    #[inline] pub(crate) fn raw(&self) -> &GpuExternalTexture { &self.raw }
}

pub(crate) struct QueueInner {
    pub(crate) raw: GpuQueue,
    /// Set only on WebKit, where `GPUQueue.writeTexture` can silently drop entire uploads.
    staging_device: Option<GpuDevice>,
    max_buffer_size: u64,
    next_submission: Cell<u64>,
    in_flight: Cell<u32>,
    pub(super) retained_scratch_pool: RefCell<Vec<Vec<WebGpuBuffer>>>,
    retained_pool_closed: Cell<bool>,
    write_scratch: RefCell<Vec<u8>>,
}

impl QueueInner {
    pub(crate) fn new(raw: GpuQueue, staging_device: Option<GpuDevice>, max_buffer_size: u64) -> Self {
        Self { raw, staging_device, max_buffer_size, next_submission: Cell::new(1), in_flight: Cell::new(0), retained_scratch_pool: RefCell::new(Vec::new()), retained_pool_closed: Cell::new(false), write_scratch: RefCell::new(Vec::new()) }
    }
    #[inline] pub(super) fn pop_retained_scratch(&self) -> Vec<WebGpuBuffer> { pop_retained_scratch(&self.retained_scratch_pool) }
    #[inline] pub(super) fn recycle_retained_scratch(&self, buffers: Vec<WebGpuBuffer>) { recycle_retained_scratch(&self.retained_scratch_pool, &self.retained_pool_closed, buffers); }
}
pub(super) const MAX_WRITE_SCRATCH_CAP: usize = 1 << 20;
#[inline] pub(super) fn take_write_scratch(slot: &RefCell<Vec<u8>>, len: usize) -> Vec<u8> { let mut b = slot.try_borrow_mut().ok().map_or_else(Vec::new, |mut s| core::mem::take(&mut *s)); b.clear(); b.resize(len, 0); b }
#[inline] pub(super) fn recycle_write_scratch(slot: &RefCell<Vec<u8>>, closed: &Cell<bool>, mut b: Vec<u8>) {
    b.clear();
    let cap = b.capacity();
    if !closed.get() && cap > 0 && cap <= MAX_WRITE_SCRATCH_CAP && let Ok(mut s) = slot.try_borrow_mut() && cap > s.capacity() { *s = b; }
}
#[inline] pub(super) fn clear_write_scratch(slot: &RefCell<Vec<u8>>) { if let Ok(mut s) = slot.try_borrow_mut() { *s = Vec::new(); } }

/// Concrete browser `GPUQueue` handle.
#[derive(Clone)]
pub struct WebGpuQueue { pub(crate) inner: Rc<QueueInner> }

impl fmt::Debug for WebGpuQueue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebGpuQueue").field("in_flight", &self.inner.in_flight.get()).finish()
    }
}

impl WebGpuQueue {
    pub(crate) fn new(inner: QueueInner) -> Self { Self { inner: Rc::new(inner) } }
    /// Borrows the underlying browser `GPUQueue` JS object.
    #[inline] #[must_use] pub fn as_js_value(&self) -> &JsValue { self.inner.raw.as_ref() }
    #[inline] pub(crate) fn in_flight_submissions(&self) -> u32 { self.inner.in_flight.get() }
    pub(super) fn clear_retained_scratch_pool(&self) { clear_retained_scratch(&self.inner.retained_scratch_pool, &self.inner.retained_pool_closed); clear_write_scratch(&self.inner.write_scratch); clear_map_scratch_pool(); }

    /// Writes `data` directly from WASM linear memory via `queue.writeBuffer(buf, off, mem, ptr, len)`.
    /// Bounded strictly to `[ptr..ptr + data.len()]` by the IDL `size` parameter with zero copy.
    pub fn write_buffer(&self, buffer: &WebGpuBuffer, offset: BufferAddress, data: &[u8]) {
        if data.is_empty() { return; }
        let memory = wasm_memory_buffer();
        self.inner.raw.write_buffer_with_byte_offset_and_byte_length(
            buffer.raw(),
            offset as f64,
            &memory,
            data.as_ptr() as usize as f64,
            data.len() as f64,
        );
    }

    #[must_use] pub fn write_buffer_with(&self, buffer: &WebGpuBuffer, offset: BufferAddress, size: BufferSize) -> Option<QueueWriteBufferView<'_>> {
        let len = usize::try_from(size.get()).ok()?;
        Some(QueueWriteBufferView { queue: self, buffer: buffer.clone(), offset, data: take_write_scratch(&self.inner.write_scratch, len) })
    }

    /// Writes texels into `texture` using a strictly bounded `Uint8Array::view(data)` preserving
    /// `data_layout.offset`, so a short slice can never read unrelated adjacent WASM memory.
    ///
    /// On WebKit, routes valid non-empty uploads through a `mappedAtCreation` staging buffer and
    /// `copyBufferToTexture` to work around intermittent silently dropped `queue.writeTexture`
    /// calls.
    #[allow(unsafe_code)]
    pub fn write_texture(&self, texture: TexelCopyTextureInfo<&WebGpuTexture>, data: &[u8], data_layout: TexelCopyBufferLayout, size: Extent3d) {
        if let Some(device) = &self.inner.staging_device
            && self.try_write_texture_staged(device, &texture, data, data_layout, size)
        {
            return;
        }
        with_atom(texture_aspect_atom(texture.aspect), |aspect| {
            // SAFETY: `Uint8Array::view(data)` borrows `data` in WASM linear memory strictly
            // bounded to `data.len()` bytes; `aspect` is already initialized and no Rust
            // allocations happen before `queue_write_texture` finishes copying synchronously inside
            // the browser WebGPU implementation, and `view` is dropped right after.
            let view = unsafe { Uint8Array::view(data) };
            hot::queue_write_texture(
                &self.inner.raw, texture.texture.raw(), texture.mip_level,
                texture.origin.x, texture.origin.y, texture.origin.z, aspect, view.as_ref(),
                data_layout.offset as f64,
                data_layout.bytes_per_row.is_some(), data_layout.bytes_per_row.unwrap_or(0),
                data_layout.rows_per_image.is_some(), data_layout.rows_per_image.unwrap_or(0),
                size.width, size.height, size.depth_or_array_layers,
            );
        });
    }

    /// Stages a `write_texture` upload through a 256-byte-row-aligned `mappedAtCreation` buffer
    /// and `copyBufferToTexture`, returning `false` when the caller should fall back to
    /// `queue.writeTexture` (empty/invalid/oversized upload or synchronous allocation failure).
    #[inline(never)]
    fn try_write_texture_staged(
        &self,
        device: &GpuDevice,
        texture: &TexelCopyTextureInfo<&WebGpuTexture>,
        data: &[u8],
        data_layout: TexelCopyBufferLayout,
        size: Extent3d,
    ) -> bool {
        let Some(layout) = staged_texture_write_layout(
            texture.texture.format(),
            texture.aspect,
            data.len(),
            data_layout,
            size,
            self.inner.max_buffer_size,
        ) else {
            return false;
        };

        let desc = js_obj();
        set_f64(&desc, Atom::Size, layout.buffer_size as f64);
        set_u32(&desc, Atom::Usage, BufferUsages::COPY_SRC.bits());
        set_bool(&desc, Atom::MappedAtCreation, true);
        let Ok(staging) = device.try_create_buffer(&desc) else {
            return false;
        };
        let Ok(range) = staging.get_mapped_range_with_offset_and_size(0.0, layout.buffer_size as f64) else {
            staging.destroy();
            return false;
        };

        {
            let mapped = Uint8Array::new(&range);
            let use_scratch = layout.needs_scratch(STAGED_WRITE_CHUNK_BYTES);
            let mut scratch = if use_scratch {
                take_write_scratch(&self.inner.write_scratch, 0)
            } else {
                Vec::new()
            };
            for_each_packed_chunk(data, &layout, &mut scratch, STAGED_WRITE_CHUNK_BYTES, |dst_off, chunk| {
                if dst_off == 0 && chunk.len() as u64 == layout.buffer_size {
                    mapped.copy_from(chunk);
                } else {
                    mapped.subarray(dst_off, dst_off + chunk.len() as u32).copy_from(chunk);
                }
            });
            if use_scratch {
                recycle_write_scratch(&self.inner.write_scratch, &self.inner.retained_pool_closed, scratch);
            }
        }
        drop(range);
        staging.unmap();

        let encoder = device.create_command_encoder_empty();
        with_atom(texture_aspect_atom(texture.aspect), |aspect| {
            hot::copy_buffer_to_texture(
                &encoder,
                &staging,
                0.0,
                true,
                layout.dst_bytes_per_row,
                size.depth_or_array_layers > 1,
                layout.dst_rows_per_image,
                texture.texture.raw(),
                texture.mip_level,
                texture.origin.x,
                texture.origin.y,
                texture.origin.z,
                aspect,
                size.width,
                size.height,
                size.depth_or_array_layers,
            );
        });
        let cmd = encoder.finish();
        self.inner.raw.submit(&Array::of1(cmd.as_ref()));

        // Defer `.destroy()` until the GPU finishes the copy, matching `submit_batch`.
        self.inner.in_flight.set(self.inner.in_flight.get().saturating_add(1));
        let inner = Rc::clone(&self.inner);
        let promise = self.inner.raw.on_submitted_work_done();
        spawn_local(async move {
            let _settled = JsFuture::from(promise).await;
            inner.in_flight.set(inner.in_flight.get().saturating_sub(1));
            staging.destroy();
        });
        true
    }

    /// Uploads a `VideoFrame`, `ImageBitmap`, `HtmlCanvasElement`, `OffscreenCanvas`, or
    /// `HtmlVideoElement` directly into `destination` with zero CPU pixel copy.
    pub fn copy_external_image_to_texture(&self, source: &CopyExternalImageSourceInfo, destination: CopyExternalImageDestInfo<&WebGpuTexture>, copy_size: Extent3d) {
        if let Err(err) = self.try_copy_external_image_to_texture(source, destination, copy_size) {
            console_warn(&format!("rune-gpu: copyExternalImageToTexture failed: {err}"));
        }
    }

    /// Like [`Self::copy_external_image_to_texture`], returning `Err` instead of trapping when the
    /// browser throws synchronously (for example `InvalidStateError` on a detached `ImageBitmap`).
    pub fn try_copy_external_image_to_texture(&self, source: &CopyExternalImageSourceInfo, destination: CopyExternalImageDestInfo<&WebGpuTexture>, copy_size: Extent3d) -> Result<(), String> {
        let src_obj = js_obj();
        set_prop(&src_obj, Atom::Source, source.source.as_js_value());
        set_prop(&src_obj, Atom::Origin, build_origin_2d(source.origin).as_ref());
        set_bool(&src_obj, Atom::FlipY, source.flip_y);

        let dst_obj = build_texel_copy_texture(&destination.to_untagged());
        set_cached_str(&dst_obj, Atom::ColorSpace, predefined_color_space_to_webgpu(destination.color_space));
        set_bool(&dst_obj, Atom::PremultipliedAlpha, destination.premultiplied_alpha);

        self.inner
            .raw
            .copy_external_image_to_texture(&src_obj, &dst_obj, &build_extent_3d(copy_size))
            .map_err(|err| js_error_message(&err))
    }

    /// Submits command buffers, tracks in-flight queue completion accurately (including render-only
    /// and texture-only submits), triggers deferred `map_buffer_on_submit` mappings, and retires
    /// deferred buffer `.destroy()` requests + `on_submitted_work_done` callbacks on completion.
    #[inline] pub fn submit<I: IntoIterator<Item = WebGpuCommandBuffer>>(&self, command_buffers: I) -> SubmissionIndex { self.submit_batch(command_buffers.into_iter().collect()) }
    #[inline(never)] fn submit_batch(&self, mut batch: rune_alloc::SmallBuf<WebGpuCommandBuffer, 4>) -> SubmissionIndex {
        let mut retained_buffers = Vec::new();
        let (js_arr, pending_maps, work_done, cmd_count) = if batch.len() == 1 && let Some(mut cmd) = batch.pop() {
            let (raw, maps, callbacks, buffers) = cmd.take_for_submit();
            merge_retained_scratch(&self.inner.retained_scratch_pool, &self.inner.retained_pool_closed, &mut retained_buffers, buffers);
            (Array::of1(raw.as_ref()), maps, callbacks, 1u32)
        } else {
            let js_arr = Array::new();
            let mut pending_maps = Vec::new();
            let mut work_done = Vec::new();
            let mut cmd_count = 0u32;
            for mut cmd in batch {
                let (raw, maps, callbacks, buffers) = cmd.take_for_submit();
                js_arr.push(raw.as_ref());
                pending_maps.extend(maps);
                work_done.extend(callbacks);
                merge_retained_scratch(&self.inner.retained_scratch_pool, &self.inner.retained_pool_closed, &mut retained_buffers, buffers);
                cmd_count += 1;
            }
            (js_arr, pending_maps, work_done, cmd_count)
        };

        self.inner.raw.submit(&js_arr);

        for map in pending_maps {
            map.buffer
                .slice(map.offset..map.offset.saturating_add(map.size))
                .map_async(map.mode, map.callback);
        }

        let seq = self.inner.next_submission.get();
        self.inner.next_submission.set(seq.wrapping_add(1));

        if cmd_count > 0 || !retained_buffers.is_empty() || !work_done.is_empty() {
            self.inner.in_flight.set(self.inner.in_flight.get().saturating_add(1));
            let inner = Rc::clone(&self.inner);
            let promise = self.inner.raw.on_submitted_work_done();
            spawn_local(async move {
                let _settled = JsFuture::from(promise).await;
                inner.in_flight.set(inner.in_flight.get().saturating_sub(1));
                for buf in retained_buffers.drain(..) { buf.release_use(); }
                inner.recycle_retained_scratch(retained_buffers);
                for cb in work_done { cb(); }
            });
        }

        SubmissionIndex::new(seq)
    }

    #[inline]
    #[must_use]
    pub fn get_timestamp_period(&self) -> f32 {
        1.0
    }

    /// Presents a surface texture acquired from a [`crate::webgpu::surface::WebGpuSurface`].
    #[inline]
    pub fn present(&self, frame: crate::webgpu::surface::WebGpuSurfaceTexture) {
        frame.present();
    }

    pub fn on_submitted_work_done(&self, callback: impl FnOnce() + 'static) {
        self.inner.in_flight.set(self.inner.in_flight.get().saturating_add(1));
        let inner = Rc::clone(&self.inner);
        let promise = self.inner.raw.on_submitted_work_done();
        spawn_local(async move {
            let _settled = JsFuture::from(promise).await;
            inner.in_flight.set(inner.in_flight.get().saturating_sub(1));
            callback();
        });
    }
}

impl WebGpuDevice {
    #[must_use] pub fn create_buffer(&self, desc: &BufferDescriptor<Label<'_>>) -> WebGpuBuffer {
        let obj = js_obj();
        set_label(&obj, desc.label);
        set_f64(&obj, Atom::Size, desc.size as f64);
        set_u32(&obj, Atom::Usage, desc.usage.bits());
        set_bool(&obj, Atom::MappedAtCreation, desc.mapped_at_creation);
        let initial_map = if desc.mapped_at_creation {
            Some(MappedSession::new(0, desc.size, true, true))
        } else {
            None
        };
        WebGpuBuffer {
            inner: Rc::new(BufferInner {
                raw: self.raw().create_buffer(&obj),
                size: desc.size,
                usage: desc.usage,
                in_use: Cell::new(0),
                last_retained_encoder: Cell::new(0),
                pending_destroy: Cell::new(false),
                destroyed: Cell::new(false),
                map: RefCell::new(MapTracking {
                    session: initial_map,
                    active_views: 0,
                    active_ranges: Vec::new(),
                }),
            }),
        }
    }

    #[must_use] pub fn create_texture(
        &self,
        desc: &TextureDescriptor<Label<'_>, &[TextureFormat]>,
    ) -> WebGpuTexture {
        let obj = js_obj();
        set_label(&obj, desc.label);
        set_prop(&obj, Atom::Size, build_extent_3d(desc.size).as_ref());
        set_u32(&obj, Atom::MipLevelCount, desc.mip_level_count);
        set_u32(&obj, Atom::SampleCount, desc.sample_count);
        set_cached_str(&obj, Atom::Dimension, texture_dimension_to_webgpu(desc.dimension));
        if let Some(fmt) = texture_format_to_webgpu(desc.format) {
            set_cached_str(&obj, Atom::Format, fmt);
        }
        set_u32(&obj, Atom::Usage, desc.usage.bits());
        if !desc.view_formats.is_empty() {
            let arr = Array::new();
            for &vf in desc.view_formats {
                if let Some(name) = texture_format_to_webgpu(vf) {
                    with_cached_str(name, |v| { arr.push(v); });
                }
            }
            set_prop(&obj, Atom::ViewFormats, arr.as_ref());
        }
        WebGpuTexture {
            inner: Rc::new(TextureInner {
                raw: self.raw().create_texture(&obj),
                size: desc.size,
                mip_level_count: desc.mip_level_count,
                sample_count: desc.sample_count,
                dimension: desc.dimension,
                format: desc.format,
                usage: desc.usage,
                owns_raw: true,
            }),
        }
    }

    #[must_use] pub fn create_sampler(&self, desc: &SamplerDescriptor<Label<'_>>) -> WebGpuSampler {
        let obj = js_obj();
        set_label(&obj, desc.label);
        set_cached_str(&obj, Atom::AddressModeU, address_mode_to_webgpu(desc.address_mode_u));
        set_cached_str(&obj, Atom::AddressModeV, address_mode_to_webgpu(desc.address_mode_v));
        set_cached_str(&obj, Atom::AddressModeW, address_mode_to_webgpu(desc.address_mode_w));
        set_cached_str(&obj, Atom::MagFilter, filter_mode_to_webgpu(desc.mag_filter));
        set_cached_str(&obj, Atom::MinFilter, filter_mode_to_webgpu(desc.min_filter));
        set_cached_str(&obj, Atom::MipmapFilter, mipmap_filter_mode_to_webgpu(desc.mipmap_filter));
        set_f64(&obj, Atom::LodMinClamp, f64::from(desc.lod_min_clamp));
        set_f64(&obj, Atom::LodMaxClamp, f64::from(desc.lod_max_clamp));
        if let Some(cmp) = desc.compare {
            set_cached_str(&obj, Atom::Compare, compare_function_to_webgpu(cmp));
        }
        set_u32(&obj, Atom::MaxAnisotropy, u32::from(desc.anisotropy_clamp.max(1)));
        WebGpuSampler { raw: Rc::new(self.raw().create_sampler(&obj)) }
    }

    #[must_use] pub fn create_query_set(&self, desc: &QuerySetDescriptor<Label<'_>>) -> WebGpuQuerySet {
        let obj = js_obj();
        set_label(&obj, desc.label);
        set_cached_str(&obj, Atom::Type, query_type_to_webgpu(desc.ty).unwrap_or("timestamp"));
        set_u32(&obj, Atom::Count, desc.count);
        WebGpuQuerySet { raw: Rc::new(self.raw().create_query_set(&obj)) }
    }

    #[must_use] pub fn import_external_texture_js(&self, source: &JsValue, color_space: crate::types::PredefinedColorSpace, label: Label<'_>) -> WebGpuExternalTexture {
        let obj = js_obj();
        set_label(&obj, label);
        set_prop(&obj, Atom::Source, source);
        set_cached_str(&obj, Atom::ColorSpace, predefined_color_space_to_webgpu(color_space));
        WebGpuExternalTexture { raw: Rc::new(self.raw().import_external_texture(&obj)) }
    }

    #[must_use] pub fn create_external_texture(&self, _desc: &ExternalTextureDescriptor<Label<'_>>, _planes: &[&WebGpuTextureView]) -> WebGpuExternalTexture { panic!("WebGPU external textures must be imported via import_external_texture_js") }
}

pub(crate) fn build_texel_copy_texture(info: &TexelCopyTextureInfo<&WebGpuTexture>) -> Object {
    let obj = js_obj();
    set_prop(&obj, Atom::Texture, info.texture.raw().as_ref());
    set_u32(&obj, Atom::MipLevel, info.mip_level);
    set_prop(&obj, Atom::Origin, build_origin_3d(info.origin).as_ref());
    set_atom(&obj, Atom::Aspect, texture_aspect_atom(info.aspect));
    obj
}
