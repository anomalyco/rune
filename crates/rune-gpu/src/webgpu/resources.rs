//! WebGPU buffers (with cached `getMappedRange` backing, live-view tracking, `WriteOnly` slicing,
//! and built-in deferred `.destroy()`), textures, views, samplers, query sets, external textures,
//! bounded zero-copy `write_buffer` / `write_texture`, and external image uploads.

use core::cell::{Cell, RefCell};
use core::fmt;
use core::num::NonZeroU64;
use core::ops::{Bound, Deref, DerefMut, RangeBounds};
use core::slice::SliceIndex;
use std::rc::Rc;

use js_sys::{Array, ArrayBuffer, Object, Uint8Array};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{JsFuture, spawn_local};

use crate::types::{
    BufferAddress, BufferAsyncError, BufferDescriptor, BufferSize, BufferUsages,
    CopyExternalImageDestInfo, Extent3d, ExternalTextureDescriptor, Label, MapMode, MapRangeError,
    Origin2d, Origin3d, QuerySetDescriptor, SamplerDescriptor, SubmissionIndex,
    TexelCopyBufferLayout, TexelCopyTextureInfo, TextureDescriptor, TextureDimension,
    TextureFormat, TextureUsages, TextureViewDescriptor,
};

use super::bindings::{
    GpuBuffer, GpuExternalTexture, GpuQuerySet, GpuQueue, GpuSampler, GpuTexture, GpuTextureView,
    build_extent_3d, build_origin_2d, build_origin_3d, build_texel_copy_layout, js_error_message,
    js_obj, set_bool, set_f64, set_label, set_prop, set_str, set_u32,
    wasm_memory_buffer,
};
use super::command::WebGpuCommandBuffer;
use super::device::WebGpuDevice;
use super::pipeline::{BindingResource, BufferBinding};
use super::{
    WriteOnly, address_mode_to_webgpu, compare_function_to_webgpu, filter_mode_to_webgpu,
    mipmap_filter_mode_to_webgpu, predefined_color_space_to_webgpu, query_type_to_webgpu,
    texture_aspect_to_webgpu, texture_dimension_to_webgpu, texture_format_to_webgpu,
    texture_view_dimension_to_webgpu, validate_mapped_subrange, webgpu_to_texture_format,
};

const MAP_READ_BIT: u32 = 1;
const MAP_WRITE_BIT: u32 = 2;

/// Source object for [`WebGpuQueue::copy_external_image_to_texture`], matching `rune-media`.
#[derive(Clone, Debug)]
pub enum ExternalImageSource {
    VideoFrame(web_sys::VideoFrame),
    ImageBitmap(web_sys::ImageBitmap),
    HTMLCanvasElement(web_sys::HtmlCanvasElement),
    OffscreenCanvas(web_sys::OffscreenCanvas),
    HTMLVideoElement(web_sys::HtmlVideoElement),
}

impl ExternalImageSource {
    fn as_js_value(&self) -> &JsValue { match self { Self::VideoFrame(v) => v.as_ref(), Self::ImageBitmap(v) => v.as_ref(), Self::HTMLCanvasElement(v) => v.as_ref(), Self::OffscreenCanvas(v) => v.as_ref(), Self::HTMLVideoElement(v) => v.as_ref() } }
}

/// Source descriptor for [`WebGpuQueue::copy_external_image_to_texture`].
#[derive(Clone, Debug)]
pub struct CopyExternalImageSourceInfo {
    pub source: ExternalImageSource,
    pub origin: Origin2d,
    pub flip_y: bool,
}

struct MappedSession {
    offset: BufferAddress,
    size: BufferAddress,
    writable: bool,
    backing: Option<ArrayBuffer>,
}

#[derive(Default)]
struct MapTracking {
    session: Option<MappedSession>,
    active_views: u32,
    active_ranges: Vec<(BufferAddress, BufferAddress, bool)>,
}

pub(crate) struct BufferInner {
    pub(crate) raw: GpuBuffer,
    size: BufferAddress,
    usage: BufferUsages,
    in_use: Cell<u32>,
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

    fn acquire_view(
        &self,
        req_start: BufferAddress,
        req_len: BufferAddress,
        want_mut: bool,
    ) -> Result<Uint8Array, MapRangeError> {
        if self.destroyed.get() {
            return Err(MapRangeError("buffer has been destroyed".into()));
        }
        let req_end = req_start
            .checked_add(req_len)
            .ok_or_else(|| MapRangeError("mapped range overflow".into()))?;
        let mut tracking = self.map.borrow_mut();
        let (map_start, map_end, writable, has_backing) = {
            let Some(session) = tracking.session.as_ref() else {
                return Err(MapRangeError(
                    "tried to call get_mapped_range(_mut) on an unmapped buffer".into(),
                ));
            };
            (
                session.offset,
                session.offset.saturating_add(session.size),
                session.writable,
                session.backing.is_some(),
            )
        };
        validate_mapped_subrange(
            map_start,
            map_end,
            writable,
            req_start,
            req_end,
            want_mut,
            &tracking.active_ranges,
        )?;
        if !has_backing {
            let ab = self
                .raw
                .get_mapped_range_with_offset_and_size(map_start as f64, (map_end - map_start) as f64)
                .map_err(|err| MapRangeError(js_error_message(&err)))?;
            if let Some(session) = tracking.session.as_mut() {
                session.backing = Some(ab);
            }
        }
        let ab = tracking
            .session
            .as_ref()
            .and_then(|s| s.backing.as_ref())
            .ok_or_else(|| MapRangeError("missing mapped ArrayBuffer backing".into()))?;
        let rel_offset = u32::try_from(req_start - map_start)
            .map_err(|_| MapRangeError("mapped offset exceeds u32".into()))?;
        let byte_len = u32::try_from(req_len)
            .map_err(|_| MapRangeError("mapped length exceeds u32".into()))?;
        let view = Uint8Array::new_with_byte_offset_and_length(ab, rel_offset, byte_len);
        tracking.active_views = tracking.active_views.saturating_add(1);
        tracking.active_ranges.push((req_start, req_end, want_mut));
        Ok(view)
    }

    fn release_view(&self, range: (BufferAddress, BufferAddress), is_mut: bool) {
        let mut tracking = self.map.borrow_mut();
        tracking.active_views = tracking.active_views.saturating_sub(1);
        if let Some(pos) = tracking
            .active_ranges
            .iter()
            .position(|&(s, e, m)| s == range.0 && e == range.1 && m == is_mut)
        {
            tracking.active_ranges.swap_remove(pos);
        }
    }

    fn can_flush_mut(&self) -> bool {
        !self.destroyed.get() && self.map.borrow().session.as_ref().is_some_and(|s| s.writable)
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
        WebGpuBufferSlice { buffer: self, offset, size }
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

pub(crate) fn clamp_buffer_range(
    bounds: impl RangeBounds<BufferAddress>,
    len: BufferAddress,
) -> (BufferAddress, BufferAddress) {
    let start = match bounds.start_bound() {
        Bound::Included(&b) => b,
        Bound::Excluded(&b) => b.saturating_add(1),
        Bound::Unbounded => 0,
    };
    let end = match bounds.end_bound() {
        Bound::Included(&b) => b.saturating_add(1),
        Bound::Excluded(&b) => b,
        Bound::Unbounded => len,
    };
    let s = start.min(len);
    let e = end.clamp(s, len);
    (s, e - s)
}

/// Borrowed byte subrange of a [`WebGpuBuffer`].
#[derive(Clone, Copy, Debug)]
pub struct WebGpuBufferSlice<'a> {
    buffer: &'a WebGpuBuffer,
    offset: BufferAddress,
    size: BufferAddress,
}

impl<'a> WebGpuBufferSlice<'a> {
    #[inline] #[must_use] pub fn buffer(&self) -> &'a WebGpuBuffer { self.buffer }
    #[inline] #[must_use] pub fn offset(&self) -> BufferAddress { self.offset }
    #[inline] #[must_use] pub fn size(&self) -> BufferSize {
        NonZeroU64::new(self.size).expect("BufferSlice size must be non-zero")
    }
    #[inline] #[must_use] pub fn byte_len(&self) -> BufferAddress { self.size }

    pub fn map_async(
        &self,
        mode: MapMode,
        callback: impl FnOnce(Result<(), BufferAsyncError>) + 'static,
    ) {
        let mode_bits = match mode { MapMode::Read => MAP_READ_BIT, MapMode::Write => MAP_WRITE_BIT };
        let promise = self.buffer.raw().map_async(mode_bits, self.offset as f64, self.size as f64);
        let inner = Rc::clone(&self.buffer.inner);
        let (offset, size, writable) = (self.offset, self.size, mode == MapMode::Write);
        spawn_local(async move {
            let outcome = match JsFuture::from(promise).await {
                Ok(_) => {
                    if !inner.destroyed.get() {
                        inner.map.borrow_mut().session =
                            Some(MappedSession { offset, size, writable, backing: None });
                    }
                    Ok(())
                }
                Err(_) => Err(BufferAsyncError),
            };
            callback(outcome);
        });
    }

    pub fn get_mapped_range(&self) -> Result<WebGpuBufferView, MapRangeError> {
        let u8_view = self.buffer.inner.acquire_view(self.offset, self.size, false)?;
        let mut data = vec![0u8; u8_view.length() as usize];
        u8_view.copy_to(&mut data);
        Ok(WebGpuBufferView {
            buffer: self.buffer.clone(),
            range: (self.offset, self.offset.saturating_add(self.size)),
            data,
        })
    }

    pub fn get_mapped_range_mut(&self) -> Result<WebGpuBufferViewMut, MapRangeError> {
        let u8_view = self.buffer.inner.acquire_view(self.offset, self.size, true)?;
        let mut data = vec![0u8; u8_view.length() as usize];
        u8_view.copy_to(&mut data);
        Ok(WebGpuBufferViewMut {
            buffer: self.buffer.clone(),
            range: (self.offset, self.offset.saturating_add(self.size)),
            target: u8_view,
            data,
        })
    }
}

/// Owned immutable host view over a mapped browser `GPUBuffer` range.
#[derive(Debug)]
pub struct WebGpuBufferView {
    buffer: WebGpuBuffer,
    range: (BufferAddress, BufferAddress),
    data: Vec<u8>,
}

impl Deref for WebGpuBufferView { type Target = [u8]; #[inline] fn deref(&self) -> &[u8] { &self.data } }

impl Drop for WebGpuBufferView { fn drop(&mut self) { self.buffer.inner.release_view(self.range, false); } }

/// Owned mutable host view over a mapped browser `GPUBuffer` range; writes back to JS on [`Drop`].
#[derive(Debug)]
pub struct WebGpuBufferViewMut {
    buffer: WebGpuBuffer,
    range: (BufferAddress, BufferAddress),
    target: Uint8Array,
    data: Vec<u8>,
}

impl WebGpuBufferViewMut {
    #[inline] pub fn slice<I: SliceIndex<[u8], Output = [u8]>>(&mut self, bounds: I) -> WriteOnly<'_, [u8]> { WriteOnly::new(&mut self.data[bounds]) }

    #[inline] pub fn copy_from_slice(&mut self, src: &[u8]) { self.data.copy_from_slice(src); }
}

impl Deref for WebGpuBufferViewMut { type Target = [u8]; #[inline] fn deref(&self) -> &[u8] { &self.data } }

impl DerefMut for WebGpuBufferViewMut { #[inline] fn deref_mut(&mut self) -> &mut [u8] { &mut self.data } }

impl Drop for WebGpuBufferViewMut {
    fn drop(&mut self) {
        if self.buffer.inner.can_flush_mut() {
            self.target.copy_from(&self.data);
        }
        self.buffer.inner.release_view(self.range, true);
    }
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
impl Drop for QueueWriteBufferView<'_> { fn drop(&mut self) { self.queue.write_buffer(&self.buffer, self.offset, &self.data); } }

struct TextureInner {
    raw: GpuTexture,
    size: Extent3d,
    mip_level_count: u32,
    sample_count: u32,
    dimension: TextureDimension,
    format: TextureFormat,
    usage: TextureUsages,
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
            depth_or_array_layers: raw.depth_or_array_layers(),
        };
        let dimension = match raw.dimension().as_str() {
            "1d" => TextureDimension::D1,
            "3d" => TextureDimension::D3,
            _ => TextureDimension::D2,
        };
        let format = webgpu_to_texture_format(&raw.format()).unwrap_or(fallback_format);
        let usage = TextureUsages::from_bits_truncate(raw.usage()) | fallback_usage;
        Self {
            inner: Rc::new(TextureInner {
                mip_level_count: raw.mip_level_count(),
                sample_count: raw.sample_count(),
                raw,
                size,
                dimension,
                format,
                usage,
            }),
        }
    }

    #[inline] pub(crate) fn raw(&self) -> &GpuTexture { &self.inner.raw }

    #[must_use] pub fn create_view(&self, desc: &TextureViewDescriptor<Label<'_>>) -> WebGpuTextureView {
        let obj = js_obj();
        set_label(&obj, desc.label);
        if let Some(fmt) = desc.format.and_then(texture_format_to_webgpu) { set_str(&obj, "format", fmt); }
        if let Some(dim) = desc.dimension { set_str(&obj, "dimension", texture_view_dimension_to_webgpu(dim)); }
        if let Some(usage) = desc.usage { set_u32(&obj, "usage", usage.bits()); }
        set_str(&obj, "aspect", texture_aspect_to_webgpu(desc.aspect));
        set_u32(&obj, "baseMipLevel", desc.base_mip_level);
        if let Some(mips) = desc.mip_level_count { set_u32(&obj, "mipLevelCount", mips); }
        set_u32(&obj, "baseArrayLayer", desc.base_array_layer);
        if let Some(layers) = desc.array_layer_count { set_u32(&obj, "arrayLayerCount", layers); }
        WebGpuTextureView { raw: Rc::new(self.inner.raw.create_view_with_descriptor(&obj)), texture: self.clone() }
    }

    #[inline] pub fn destroy(&self) { self.inner.raw.destroy(); }
    #[inline] #[must_use] pub fn size(&self) -> Extent3d { self.inner.size }
    #[inline] #[must_use] pub fn width(&self) -> u32 { self.inner.size.width }
    #[inline] #[must_use] pub fn height(&self) -> u32 { self.inner.size.height }
    #[inline] #[must_use] pub fn depth_or_array_layers(&self) -> u32 { self.inner.size.depth_or_array_layers }
    #[inline] #[must_use] pub fn mip_level_count(&self) -> u32 { self.inner.mip_level_count }
    #[inline] #[must_use] pub fn sample_count(&self) -> u32 { self.inner.sample_count }
    #[inline] #[must_use] pub fn dimension(&self) -> TextureDimension { self.inner.dimension }
    #[inline] #[must_use] pub fn format(&self) -> TextureFormat { self.inner.format }
    #[inline] #[must_use] pub fn usage(&self) -> TextureUsages { self.inner.usage }
    #[must_use] pub fn as_image_copy(&self) -> TexelCopyTextureInfo<&Self> { TexelCopyTextureInfo { texture: self, mip_level: 0, origin: Origin3d::ZERO, aspect: crate::types::TextureAspect::All } }
}

#[derive(Clone, Debug)]
pub struct WebGpuTextureView { pub(crate) raw: Rc<GpuTextureView>, texture: WebGpuTexture }
impl PartialEq for WebGpuTextureView { fn eq(&self, o: &Self) -> bool { Rc::ptr_eq(&self.raw, &o.raw) } }
impl Eq for WebGpuTextureView {}
impl WebGpuTextureView {
    #[inline] pub(crate) fn raw(&self) -> &GpuTextureView { &self.raw }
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
    next_submission: Cell<u64>,
    in_flight: Cell<u32>,
}

impl QueueInner {
    pub(crate) fn new(raw: GpuQueue) -> Self {
        Self { raw, next_submission: Cell::new(1), in_flight: Cell::new(0) }
    }
}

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
    #[inline] pub(crate) fn in_flight_submissions(&self) -> u32 { self.inner.in_flight.get() }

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
        Some(QueueWriteBufferView { queue: self, buffer: buffer.clone(), offset, data: vec![0u8; len] })
    }

    /// Writes texels into `texture` using a strictly bounded `Uint8Array::view(data)` preserving
    /// `data_layout.offset`, so a short slice can never read unrelated adjacent WASM memory.
    #[allow(unsafe_code)]
    pub fn write_texture(&self, texture: TexelCopyTextureInfo<&WebGpuTexture>, data: &[u8], data_layout: TexelCopyBufferLayout, size: Extent3d) {
        let dst = build_texel_copy_texture(&texture);
        let layout = build_texel_copy_layout(&data_layout);
        let extent = build_extent_3d(size);
        // SAFETY: `Uint8Array::view(data)` borrows `data` in WASM linear memory strictly bounded
        // to `data.len()` bytes; no Rust allocations happen before `write_texture` finishes copying
        // synchronously inside the browser WebGPU implementation, and `view` is dropped right after.
        let view = unsafe { Uint8Array::view(data) };
        self.inner.raw.write_texture(&dst, view.as_ref(), &layout, &extent);
    }

    /// Uploads a `VideoFrame`, `ImageBitmap`, `HtmlCanvasElement`, `OffscreenCanvas`, or
    /// `HtmlVideoElement` directly into `destination` with zero CPU pixel copy.
    pub fn copy_external_image_to_texture(&self, source: &CopyExternalImageSourceInfo, destination: CopyExternalImageDestInfo<&WebGpuTexture>, copy_size: Extent3d) {
        let src_obj = js_obj();
        set_prop(&src_obj, "source", source.source.as_js_value());
        set_prop(&src_obj, "origin", build_origin_2d(source.origin).as_ref());
        set_bool(&src_obj, "flipY", source.flip_y);

        let dst_obj = build_texel_copy_texture(&destination.to_untagged());
        set_str(&dst_obj, "colorSpace", predefined_color_space_to_webgpu(destination.color_space));
        set_bool(&dst_obj, "premultipliedAlpha", destination.premultiplied_alpha);

        self.inner
            .raw
            .copy_external_image_to_texture(&src_obj, &dst_obj, &build_extent_3d(copy_size));
    }

    /// Submits command buffers, tracks in-flight queue completion accurately (including render-only
    /// and texture-only submits), triggers deferred `map_buffer_on_submit` mappings, and retires
    /// deferred buffer `.destroy()` requests + `on_submitted_work_done` callbacks on completion.
    pub fn submit<I: IntoIterator<Item = WebGpuCommandBuffer>>(&self, command_buffers: I) -> SubmissionIndex {
        let js_arr = Array::new();
        let mut pending_maps = Vec::new();
        let mut work_done = Vec::new();
        let mut retained_buffers = Vec::new();
        let mut cmd_count = 0u32;

        for mut cmd in command_buffers {
            let (raw, maps, callbacks, buffers) = cmd.take_for_submit();
            js_arr.push(raw.as_ref());
            pending_maps.extend(maps);
            work_done.extend(callbacks);
            retained_buffers.extend(buffers);
            cmd_count += 1;
        }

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
                for buf in retained_buffers { buf.release_use(); }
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
        set_f64(&obj, "size", desc.size as f64);
        set_u32(&obj, "usage", desc.usage.bits());
        set_bool(&obj, "mappedAtCreation", desc.mapped_at_creation);
        let initial_map = if desc.mapped_at_creation {
            Some(MappedSession { offset: 0, size: desc.size, writable: true, backing: None })
        } else {
            None
        };
        WebGpuBuffer {
            inner: Rc::new(BufferInner {
                raw: self.raw().create_buffer(&obj),
                size: desc.size,
                usage: desc.usage,
                in_use: Cell::new(0),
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
        set_prop(&obj, "size", build_extent_3d(desc.size).as_ref());
        set_u32(&obj, "mipLevelCount", desc.mip_level_count);
        set_u32(&obj, "sampleCount", desc.sample_count);
        set_str(&obj, "dimension", texture_dimension_to_webgpu(desc.dimension));
        if let Some(fmt) = texture_format_to_webgpu(desc.format) { set_str(&obj, "format", fmt); }
        set_u32(&obj, "usage", desc.usage.bits());
        if !desc.view_formats.is_empty() {
            let arr = Array::new();
            for &vf in desc.view_formats {
                if let Some(name) = texture_format_to_webgpu(vf) { arr.push(&JsValue::from_str(name)); }
            }
            set_prop(&obj, "viewFormats", arr.as_ref());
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
            }),
        }
    }

    #[must_use] pub fn create_sampler(&self, desc: &SamplerDescriptor<Label<'_>>) -> WebGpuSampler {
        let obj = js_obj();
        set_label(&obj, desc.label);
        set_str(&obj, "addressModeU", address_mode_to_webgpu(desc.address_mode_u));
        set_str(&obj, "addressModeV", address_mode_to_webgpu(desc.address_mode_v));
        set_str(&obj, "addressModeW", address_mode_to_webgpu(desc.address_mode_w));
        set_str(&obj, "magFilter", filter_mode_to_webgpu(desc.mag_filter));
        set_str(&obj, "minFilter", filter_mode_to_webgpu(desc.min_filter));
        set_str(&obj, "mipmapFilter", mipmap_filter_mode_to_webgpu(desc.mipmap_filter));
        set_f64(&obj, "lodMinClamp", f64::from(desc.lod_min_clamp));
        set_f64(&obj, "lodMaxClamp", f64::from(desc.lod_max_clamp));
        if let Some(cmp) = desc.compare { set_str(&obj, "compare", compare_function_to_webgpu(cmp)); }
        set_u32(&obj, "maxAnisotropy", u32::from(desc.anisotropy_clamp.max(1)));
        WebGpuSampler { raw: Rc::new(self.raw().create_sampler(&obj)) }
    }

    #[must_use] pub fn create_query_set(&self, desc: &QuerySetDescriptor<Label<'_>>) -> WebGpuQuerySet {
        let obj = js_obj();
        set_label(&obj, desc.label);
        set_str(&obj, "type", query_type_to_webgpu(desc.ty).unwrap_or("timestamp"));
        set_u32(&obj, "count", desc.count);
        WebGpuQuerySet { raw: Rc::new(self.raw().create_query_set(&obj)) }
    }

    #[must_use] pub fn import_external_texture_js(&self, source: &JsValue, color_space: crate::types::PredefinedColorSpace, label: Label<'_>) -> WebGpuExternalTexture {
        let obj = js_obj();
        set_label(&obj, label);
        set_prop(&obj, "source", source);
        set_str(&obj, "colorSpace", predefined_color_space_to_webgpu(color_space));
        WebGpuExternalTexture { raw: Rc::new(self.raw().import_external_texture(&obj)) }
    }

    #[must_use] pub fn create_external_texture(&self, _desc: &ExternalTextureDescriptor<Label<'_>>, _planes: &[&WebGpuTextureView]) -> WebGpuExternalTexture { panic!("WebGPU external textures must be imported via import_external_texture_js") }
}

pub(crate) fn build_texel_copy_texture(info: &TexelCopyTextureInfo<&WebGpuTexture>) -> Object {
    let obj = js_obj();
    set_prop(&obj, "texture", info.texture.raw().as_ref());
    set_u32(&obj, "mipLevel", info.mip_level);
    set_prop(&obj, "origin", build_origin_3d(info.origin).as_ref());
    set_str(&obj, "aspect", texture_aspect_to_webgpu(info.aspect));
    obj
}
