//! Concrete zero-vtable resource handles for `dx12::exports`.

use core::fmt;
use core::ops::{Bound, Deref, DerefMut, Range, RangeBounds};
use std::sync::Arc;
use crate::types::DeviceKey;

use crate::error_hub::ErrorHub;
use crate::types::{
    BufferAddress, BufferAsyncError, BufferSize, BufferUsages, CompilationInfo,
    ExternalTextureParams, Extent3d, Label, MapMode, MapRangeError, Origin3d, QueryType,
    TexelCopyTextureInfo, TextureAspect, TextureDimension, TextureFormat, TextureUsages,
    TextureViewDescriptor,
};

use super::super::Dx12Error;
use super::super::command::Dx12QuerySet;
use super::super::device::{Dx12Counters, Dx12Live};
use super::super::pipeline::{
    Dx12BindGroup, Dx12BindGroupLayout, Dx12ComputePipeline, Dx12PipelineLayout,
    Dx12RenderPipeline,
};
use super::super::readback::{Dx12OwnedBufferView, Dx12OwnedBufferViewMut};
use super::super::shader::Dx12ShaderModule;
use super::super::upload::{Dx12Buffer, Dx12Sampler, Dx12Texture, Dx12TextureView};
use super::command::{BindingResource, BufferBinding};

pub(super) fn report_dx12_error(hub: &ErrorHub, err: &Dx12Error) {
    match err {
        Dx12Error::OutOfMemory(msg) => hub.report_oom(msg.clone()),
        Dx12Error::InvalidArgument(msg) => hub.report_validation(msg.clone()),
        Dx12Error::DeviceLost(msg) => {
            hub.mark_lost_now(crate::types::DeviceLostReason::Unknown, msg.clone());
        }
        Dx12Error::MissingLibrary(_) | Dx12Error::HResult { .. } => {
            hub.report_internal(err.to_string());
        }
    }
}

pub(super) fn resolve_bounds<S: RangeBounds<BufferAddress>>(bounds: S, total: u64) -> Range<u64> {
    let start = match bounds.start_bound() {
        Bound::Included(&s) => s.min(total),
        Bound::Excluded(&s) => s.saturating_add(1).min(total),
        Bound::Unbounded => 0,
    };
    let end = match bounds.end_bound() {
        Bound::Included(&e) => e.saturating_add(1).min(total),
        Bound::Excluded(&e) => e.min(total),
        Bound::Unbounded => total,
    };
    start..end.max(start)
}

#[derive(Clone)]
pub struct Buffer {
    pub(crate) raw: Option<Dx12Buffer>,
    pub(crate) hub: Arc<ErrorHub>,
    size: u64,
    usage: BufferUsages,
    _live: Option<Arc<Dx12Live>>,
}

impl fmt::Debug for Buffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dx12ExportBuffer")
            .field("valid", &self.raw.is_some())
            .field("size", &self.size)
            .finish()
    }
}
impl PartialEq for Buffer {
    fn eq(&self, other: &Self) -> bool {
        match (&self.raw, &other.raw) {
            (Some(a), Some(b)) => a.identity() == b.identity(),
            (None, None) => Arc::ptr_eq(&self.hub, &other.hub) && self.size == other.size,
            _ => false,
        }
    }
}
impl Eq for Buffer {}

impl Buffer {
    pub(super) fn valid(raw: Dx12Buffer, hub: Arc<ErrorHub>, counters: &Dx12Counters) -> Self {
        let size = raw.size();
        let usage = raw.usage();
        Self {
            raw: Some(raw),
            hub,
            size,
            usage,
            _live: Some(Arc::new(Dx12Live::new(&counters.buffers))),
        }
    }

    pub(super) fn invalid(hub: Arc<ErrorHub>, size: u64, usage: BufferUsages) -> Self {
        Self { raw: None, hub, size, usage, _live: None }
    }

    #[inline] #[must_use] pub fn size(&self) -> BufferAddress { self.size }
    #[inline] #[must_use] pub fn usage(&self) -> BufferUsages { self.usage }
    #[inline] #[must_use] pub fn raw_dx12(&self) -> Option<&Dx12Buffer> { self.raw.as_ref() }

    #[must_use]
    pub fn slice<S: RangeBounds<BufferAddress>>(&self, bounds: S) -> BufferSlice<'_> {
        let range = resolve_bounds(bounds, self.size);
        BufferSlice {
            buffer: self,
            offset: range.start,
            size: range.end.saturating_sub(range.start),
        }
    }

    #[must_use]
    pub fn as_entire_binding(&self) -> BindingResource<'_> {
        BindingResource::Buffer(self.as_entire_buffer_binding())
    }

    #[must_use]
    pub fn as_entire_buffer_binding(&self) -> BufferBinding<'_> {
        BufferBinding {
            buffer: self,
            offset: 0,
            size: BufferSize::new(self.size),
        }
    }

    pub fn map_async<S: RangeBounds<BufferAddress>>(
        &self,
        mode: MapMode,
        bounds: S,
        callback: impl FnOnce(Result<(), BufferAsyncError>) + Send + 'static,
    ) {
        self.slice(bounds).map_async(mode, callback);
    }

    pub fn get_mapped_range<S: RangeBounds<BufferAddress>>(
        &self,
        bounds: S,
    ) -> Result<BufferView, MapRangeError> {
        self.slice(bounds).get_mapped_range()
    }

    pub fn get_mapped_range_mut<S: RangeBounds<BufferAddress>>(
        &self,
        bounds: S,
    ) -> Result<BufferViewMut, MapRangeError> {
        self.slice(bounds).get_mapped_range_mut()
    }

    pub fn unmap(&self) {
        if let Some(raw) = &self.raw {
            if let Err(err) = raw.unmap() {
                report_dx12_error(&self.hub, &err);
            }
        }
    }

    pub fn destroy(&self) {
        if let Some(raw) = &self.raw {
            raw.destroy();
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct BufferSlice<'a> {
    pub(crate) buffer: &'a Buffer,
    pub(crate) offset: BufferAddress,
    pub(crate) size: BufferAddress,
}

impl<'a> BufferSlice<'a> {
    #[inline] #[must_use] pub fn buffer(&self) -> &'a Buffer { self.buffer }
    #[inline] #[must_use] pub fn offset(&self) -> BufferAddress { self.offset }
    #[inline] #[must_use] pub fn size(&self) -> BufferAddress { self.size }

    pub fn map_async(
        &self,
        mode: MapMode,
        callback: impl FnOnce(Result<(), BufferAsyncError>) + Send + 'static,
    ) {
        let Some(raw) = &self.buffer.raw else {
            callback(Err(BufferAsyncError));
            return;
        };
        let end = self.offset.saturating_add(self.size);
        raw.map_async(mode, self.offset..end, callback);
    }

    pub fn get_mapped_range(&self) -> Result<BufferView, MapRangeError> {
        let raw = self
            .buffer
            .raw
            .as_ref()
            .ok_or_else(|| MapRangeError("invalid DX12 buffer".into()))?;
        let end = self
            .offset
            .checked_add(self.size)
            .ok_or_else(|| MapRangeError("buffer range overflow".into()))?;
        let inner = raw
            .get_mapped_range_owned(self.offset..end)
            .map_err(|e| MapRangeError(e.to_string()))?;
        Ok(BufferView { inner })
    }

    pub fn get_mapped_range_mut(&self) -> Result<BufferViewMut, MapRangeError> {
        let raw = self
            .buffer
            .raw
            .as_ref()
            .ok_or_else(|| MapRangeError("invalid DX12 buffer".into()))?;
        let end = self
            .offset
            .checked_add(self.size)
            .ok_or_else(|| MapRangeError("buffer range overflow".into()))?;
        let inner = raw
            .get_mapped_range_mut_owned(self.offset..end)
            .map_err(|e| MapRangeError(e.to_string()))?;
        Ok(BufferViewMut { inner })
    }
}

pub struct BufferView {
    inner: Dx12OwnedBufferView,
}
impl fmt::Debug for BufferView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dx12ExportBufferView").field("len", &self.inner.len()).finish()
    }
}
impl Deref for BufferView {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] { &self.inner }
}

pub struct BufferViewMut {
    inner: Dx12OwnedBufferViewMut,
}
impl BufferViewMut {
    #[inline]
    pub fn slice<I: core::slice::SliceIndex<[u8], Output = [u8]>>(
        &mut self,
        bounds: I,
    ) -> crate::types::WriteOnly<'_, [u8]> {
        crate::types::WriteOnly::new(&mut self.inner[bounds])
    }
}
impl fmt::Debug for BufferViewMut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dx12ExportBufferViewMut").field("len", &self.inner.len()).finish()
    }
}
impl Deref for BufferViewMut {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] { &self.inner }
}
impl DerefMut for BufferViewMut {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] { &mut self.inner }
}

pub struct QueueWriteBufferView<'a> {
    queue: &'a super::Queue,
    buffer: &'a Buffer,
    offset: BufferAddress,
    bytes: Vec<u8>,
}

impl<'a> QueueWriteBufferView<'a> {
    pub(super) fn new(queue: &'a super::Queue, buffer: &'a Buffer, offset: BufferAddress, len: usize) -> Self {
        Self { queue, buffer, offset, bytes: vec![0u8; len] }
    }
}
impl Deref for QueueWriteBufferView<'_> {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] { &self.bytes }
}
impl DerefMut for QueueWriteBufferView<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] { &mut self.bytes }
}
impl Drop for QueueWriteBufferView<'_> {
    fn drop(&mut self) {
        self.queue.write_buffer(self.buffer, self.offset, &self.bytes);
    }
}

#[derive(Clone)]
pub struct Texture {
    pub(crate) raw: Option<Dx12Texture>,
    pub(crate) hub: Arc<ErrorHub>,
    counters: Arc<Dx12Counters>,
    size: Extent3d,
    mip_level_count: u32,
    sample_count: u32,
    dimension: TextureDimension,
    format: TextureFormat,
    usage: TextureUsages,
    _live: Option<Arc<Dx12Live>>,
}

impl fmt::Debug for Texture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dx12ExportTexture")
            .field("valid", &self.raw.is_some())
            .field("size", &self.size)
            .field("format", &self.format)
            .finish()
    }
}
impl PartialEq for Texture {
    fn eq(&self, other: &Self) -> bool {
        match (&self.raw, &other.raw) {
            (Some(a), Some(b)) => a.identity() == b.identity(),
            (None, None) => Arc::ptr_eq(&self.hub, &other.hub) && self.size == other.size,
            _ => false,
        }
    }
}
impl Eq for Texture {}

impl Texture {
    pub(super) fn valid(raw: Dx12Texture, hub: Arc<ErrorHub>, counters: Arc<Dx12Counters>, track_live: bool) -> Self {
        let size = raw.size();
        let mip_level_count = raw.mip_level_count();
        let sample_count = raw.sample_count();
        let dimension = raw.dimension();
        let format = raw.format();
        let usage = raw.usage();
        let live = track_live.then(|| Arc::new(Dx12Live::new(&counters.textures)));
        Self { raw: Some(raw), hub, counters, size, mip_level_count, sample_count, dimension, format, usage, _live: live }
    }

    pub(super) fn invalid(
        hub: Arc<ErrorHub>,
        counters: Arc<Dx12Counters>,
        desc: &crate::types::TextureDescriptor<Label<'_>, &[TextureFormat]>,
    ) -> Self {
        Self {
            raw: None,
            hub,
            counters,
            size: desc.size,
            mip_level_count: desc.mip_level_count.max(1),
            sample_count: desc.sample_count.max(1),
            dimension: desc.dimension,
            format: desc.format,
            usage: desc.usage,
            _live: None,
        }
    }

    #[inline] #[must_use] pub fn raw_dx12(&self) -> Option<&Dx12Texture> { self.raw.as_ref() }
    #[inline] #[must_use] pub fn size(&self) -> Extent3d { self.size }
    #[inline] #[must_use] pub fn width(&self) -> u32 { self.size.width }
    #[inline] #[must_use] pub fn height(&self) -> u32 { self.size.height }
    #[inline] #[must_use] pub fn depth_or_array_layers(&self) -> u32 { self.size.depth_or_array_layers }
    #[inline] #[must_use] pub fn mip_level_count(&self) -> u32 { self.mip_level_count }
    #[inline] #[must_use] pub fn sample_count(&self) -> u32 { self.sample_count }
    #[inline] #[must_use] pub fn dimension(&self) -> TextureDimension { self.dimension }
    #[inline] #[must_use] pub fn format(&self) -> TextureFormat { self.format }
    #[inline] #[must_use] pub fn usage(&self) -> TextureUsages { self.usage }

    #[must_use]
    pub fn set_next_copy_subrects(&self, rects: &[[u32; 4]]) -> bool {
        if let Some(raw) = &self.raw {
            raw.set_next_copy_subrects(rects);
            true
        } else {
            false
        }
    }

    #[must_use]
    pub fn as_image_copy(&self) -> TexelCopyTextureInfo<&Self> {
        TexelCopyTextureInfo { texture: self, mip_level: 0, origin: Origin3d::ZERO, aspect: TextureAspect::All }
    }

    #[must_use]
    pub fn create_view(&self, desc: &TextureViewDescriptor<Label<'_>>) -> TextureView {
        let Some(raw) = &self.raw else {
            return TextureView { raw: None, texture: self.clone(), _live: None };
        };
        match raw.create_view(desc) {
            Ok(v) => TextureView {
                raw: Some(v),
                texture: self.clone(),
                _live: Some(Arc::new(Dx12Live::new(&self.counters.texture_views))),
            },
            Err(err) => {
                report_dx12_error(&self.hub, &err);
                TextureView { raw: None, texture: self.clone(), _live: None }
            }
        }
    }

    pub fn destroy(&self) {}
}

#[derive(Clone)]
pub struct TextureView {
    pub(crate) raw: Option<Dx12TextureView>,
    texture: Texture,
    pub(crate) _live: Option<Arc<Dx12Live>>,
}
impl TextureView {
    #[inline]
    #[must_use]
    pub fn texture(&self) -> &Texture {
        &self.texture
    }
}
impl fmt::Debug for TextureView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dx12ExportTextureView").field("valid", &self.raw.is_some()).finish()
    }
}

#[derive(Clone)]
pub struct Sampler {
    pub(crate) id: DeviceKey,
    pub(crate) raw: Option<Dx12Sampler>,
}
impl fmt::Debug for Sampler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dx12ExportSampler").field("valid", &self.raw.is_some()).finish()
    }
}

#[derive(Clone)]
pub struct BindGroupLayout {
    pub(crate) id: DeviceKey,
    pub(crate) raw: Dx12BindGroupLayout,
}
impl fmt::Debug for BindGroupLayout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dx12ExportBindGroupLayout").finish()
    }
}

#[derive(Clone)]
pub struct BindGroup {
    pub(crate) raw: Option<Dx12BindGroup>,
    pub(crate) _live: Option<Arc<Dx12Live>>,
}
impl fmt::Debug for BindGroup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dx12ExportBindGroup").field("valid", &self.raw.is_some()).finish()
    }
}

#[derive(Clone)]
pub struct PipelineLayout {
    pub(crate) raw: Option<Dx12PipelineLayout>,
    pub(crate) layouts: Vec<Option<BindGroupLayout>>,
}
impl fmt::Debug for PipelineLayout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dx12ExportPipelineLayout").field("valid", &self.raw.is_some()).finish()
    }
}

#[derive(Clone)]
pub struct ShaderModule {
    pub(crate) raw: Option<Arc<Dx12ShaderModule>>,
}
impl PartialEq for ShaderModule {
    fn eq(&self, other: &Self) -> bool {
        match (&self.raw, &other.raw) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        }
    }
}
impl Eq for ShaderModule {}
impl fmt::Debug for ShaderModule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dx12ExportShaderModule").field("valid", &self.raw.is_some()).finish()
    }
}
impl ShaderModule {
    pub fn get_compilation_info(&self) -> core::future::Ready<CompilationInfo> {
        core::future::ready(CompilationInfo { messages: Vec::new() })
    }
}

/// DX12 does not advertise `Features::PIPELINE_CACHE`; kept as a zero-size stub for API parity.
#[derive(Clone, Debug, Default)]
pub struct PipelineCache;

impl PipelineCache {
    #[must_use]
    pub fn get_data(&self) -> Option<Vec<u8>> {
        None
    }
}

pub(crate) struct RenderPipelineInner {
    pub(crate) raw: Option<Dx12RenderPipeline>,
    pub(crate) layouts: Vec<Option<BindGroupLayout>>,
    pub(crate) _live: Option<Dx12Live>,
}
#[derive(Clone)]
pub struct RenderPipeline(pub(crate) Arc<RenderPipelineInner>);
impl PartialEq for RenderPipeline {
    fn eq(&self, other: &Self) -> bool { Arc::ptr_eq(&self.0, &other.0) }
}
impl Eq for RenderPipeline {}
impl RenderPipeline {
    pub(crate) fn new(
        raw: Option<Dx12RenderPipeline>,
        layouts: Vec<Option<BindGroupLayout>>,
        live: Option<Dx12Live>,
    ) -> Self {
        Self(Arc::new(RenderPipelineInner { raw, layouts, _live: live }))
    }
    #[inline]
    pub(crate) fn raw(&self) -> Option<&Dx12RenderPipeline> {
        self.0.raw.as_ref()
    }
    #[must_use]
    pub fn get_bind_group_layout(&self, index: u32) -> BindGroupLayout {
        self.0
            .layouts
            .get(index as usize)
            .and_then(Clone::clone)
            .unwrap_or_else(|| BindGroupLayout {
                id: DeviceKey::next(),
                raw: super::super::pipeline::Dx12BindGroupLayout::new(None, &[]),
            })
    }
}
impl fmt::Debug for RenderPipeline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dx12ExportRenderPipeline").field("valid", &self.0.raw.is_some()).finish()
    }
}

#[derive(Clone)]
pub struct ComputePipeline {
    pub(crate) raw: Option<Dx12ComputePipeline>,
    pub(crate) layouts: Vec<Option<BindGroupLayout>>,
}
impl ComputePipeline {
    #[must_use]
    pub fn get_bind_group_layout(&self, index: u32) -> BindGroupLayout {
        self.layouts
            .get(index as usize)
            .and_then(Clone::clone)
            .unwrap_or_else(|| BindGroupLayout {
                id: DeviceKey::next(),
                raw: super::super::pipeline::Dx12BindGroupLayout::new(None, &[]),
            })
    }
}
impl fmt::Debug for ComputePipeline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dx12ExportComputePipeline").field("valid", &self.raw.is_some()).finish()
    }
}

#[derive(Clone)]
pub struct QuerySet {
    pub(crate) raw: Option<Dx12QuerySet>,
    pub(crate) ty: QueryType,
    pub(crate) count: u32,
}
impl fmt::Debug for QuerySet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dx12ExportQuerySet")
            .field("valid", &self.raw.is_some())
            .field("ty", &self.ty)
            .field("count", &self.count)
            .finish()
    }
}

/// DX12 external texture holding 3 plane views and a 208-byte [`ExternalTextureParams`] CBV buffer.
#[derive(Clone)]
pub struct ExternalTexture {
    pub(crate) planes: Option<[Dx12TextureView; 3]>,
    pub(crate) params_buffer: Option<Dx12Buffer>,
    pub(crate) params: ExternalTextureParams,
}
impl ExternalTexture {
    pub fn destroy(&self) {}

    #[must_use]
    pub const fn params(&self) -> &ExternalTextureParams {
        &self.params
    }

    #[must_use]
    pub fn params_buffer(&self) -> Option<&Dx12Buffer> {
        self.params_buffer.as_ref()
    }
}

impl fmt::Debug for ExternalTexture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dx12ExportExternalTexture")
            .field("valid", &self.planes.is_some())
            .finish()
    }
}
fn opt_arc_eq<T>(a: &Option<Arc<T>>, b: &Option<Arc<T>>) -> bool {
    match (a, b) { (Some(x), Some(y)) => Arc::ptr_eq(x, y), (None, None) => true, _ => false }
}
impl PartialEq for TextureView { fn eq(&self, o: &Self) -> bool { opt_arc_eq(&self._live, &o._live) } }
impl Eq for TextureView {}
impl PartialEq for Sampler { fn eq(&self, o: &Self) -> bool { self.id == o.id } }
impl Eq for Sampler {}
impl PartialEq for BindGroupLayout { fn eq(&self, o: &Self) -> bool { self.id == o.id } }
impl Eq for BindGroupLayout {}
impl PartialEq for BindGroup { fn eq(&self, o: &Self) -> bool { opt_arc_eq(&self._live, &o._live) } }
impl Eq for BindGroup {}
impl PartialEq for PipelineLayout { fn eq(&self, o: &Self) -> bool { match (&self.raw, &o.raw) { (Some(a), Some(b)) => a.raw == b.raw, (None, None) => true, _ => false } } }
impl Eq for PipelineLayout {}
impl PartialEq for ComputePipeline { fn eq(&self, o: &Self) -> bool { match (&self.raw, &o.raw) { (Some(a), Some(b)) => a.raw == b.raw, (None, None) => true, _ => false } } }
impl Eq for ComputePipeline {}
impl PartialEq for QuerySet { fn eq(&self, o: &Self) -> bool { match (&self.raw, &o.raw) { (Some(a), Some(b)) => a.raw == b.raw, (None, None) => true, _ => false } } }
impl Eq for QuerySet {}
