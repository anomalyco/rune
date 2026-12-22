//! Concrete zero-vtable resource handles for `dx12::exports`.

use core::fmt;
use core::ops::{Bound, Deref, DerefMut, Range, RangeBounds};
use std::sync::{Arc, Weak};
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
use super::super::descriptor_heap::DescriptorHeaps;
use super::super::device::{Dx12Counters, Dx12Live};
use super::super::pipeline::{
    Dx12BindGroup, Dx12BindGroupLayout, Dx12ComputePipeline, Dx12PipelineCache,
    Dx12PipelineLayout, Dx12RenderPipeline,
};
use super::super::readback::{Dx12OwnedBufferView, Dx12OwnedBufferViewMut};
use super::super::shader::{Dx12ShaderModule, Dx12ShaderRef};
use super::super::upload::{Dx12Buffer, Dx12Sampler, Dx12Texture, Dx12TextureView, UploadSlice};
use super::command::{BindingResource, BufferBinding};

pub(super) fn report_dx12_error(hub: &ErrorHub, err: &Dx12Error) {
    match err {
        Dx12Error::OutOfMemory(msg) => hub.report_oom(msg.clone()),
        Dx12Error::InvalidArgument(msg) => hub.report_validation(msg.clone()),
        Dx12Error::DeviceLost(msg) => {
            hub.mark_lost_now(crate::types::DeviceLostReason::Unknown, msg.clone());
        }
        Dx12Error::MissingLibrary(_)
        | Dx12Error::UnsupportedResourceBindingTier { .. }
        | Dx12Error::HResult { .. } => {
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
enum BufferKind {
    Valid(Dx12Buffer),
    Invalid { hub: Weak<ErrorHub>, size: u64, usage: BufferUsages },
}

#[derive(Clone)]
pub struct Buffer(BufferKind);

impl fmt::Debug for Buffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dx12ExportBuffer")
            .field("valid", &self.raw_dx12().is_some())
            .field("size", &self.size())
            .finish()
    }
}
impl PartialEq for Buffer {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (BufferKind::Valid(a), BufferKind::Valid(b)) => a.identity() == b.identity(),
            (
                BufferKind::Invalid { hub: ha, size: sa, .. },
                BufferKind::Invalid { hub: hb, size: sb, .. },
            ) => Weak::ptr_eq(ha, hb) && sa == sb,
            _ => false,
        }
    }
}
impl Eq for Buffer {}

impl Buffer {
    pub(super) fn valid(mut raw: Dx12Buffer, hub: &Arc<ErrorHub>, counters: &Dx12Counters) -> Self {
        raw.attach_export(hub, Dx12Live::new(&counters.buffers));
        Self(BufferKind::Valid(raw))
    }

    pub(super) fn invalid(hub: Arc<ErrorHub>, size: u64, usage: BufferUsages) -> Self {
        Self(BufferKind::Invalid { hub: Arc::downgrade(&hub), size, usage })
    }

    #[inline] #[must_use] pub fn size(&self) -> BufferAddress {
        match &self.0 { BufferKind::Valid(raw) => raw.size(), BufferKind::Invalid { size, .. } => *size }
    }
    #[inline] #[must_use] pub fn usage(&self) -> BufferUsages {
        match &self.0 { BufferKind::Valid(raw) => raw.usage(), BufferKind::Invalid { usage, .. } => *usage }
    }
    #[inline] #[must_use] pub fn raw_dx12(&self) -> Option<&Dx12Buffer> {
        match &self.0 { BufferKind::Valid(raw) => Some(raw), BufferKind::Invalid { .. } => None }
    }

    #[must_use]
    pub fn slice<S: RangeBounds<BufferAddress>>(&self, bounds: S) -> BufferSlice<'_> {
        let range = resolve_bounds(bounds, self.size());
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
            size: BufferSize::new(self.size()),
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
        if let BufferKind::Valid(raw) = &self.0 {
            if let Err(err) = raw.unmap() {
                if let Some(hub) = raw.hub.upgrade() {
                    report_dx12_error(&hub, &err);
                }
            }
        }
    }

    pub fn destroy(&self) {
        if let Some(raw) = self.raw_dx12() {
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
        let Some(raw) = self.buffer.raw_dx12() else {
            callback(Err(BufferAsyncError));
            return;
        };
        let end = self.offset.saturating_add(self.size);
        raw.map_async(mode, self.offset..end, callback);
    }

    pub fn get_mapped_range(&self) -> Result<BufferView, MapRangeError> {
        let raw = self
            .buffer
            .raw_dx12()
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
            .raw_dx12()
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
    slice: Option<UploadSlice>,
}

impl<'a> QueueWriteBufferView<'a> {
    pub(super) fn new(
        queue: &'a super::Queue,
        buffer: &'a Buffer,
        offset: BufferAddress,
        slice: UploadSlice,
    ) -> Self {
        Self { queue, buffer, offset, slice: Some(slice) }
    }
}
impl Deref for QueueWriteBufferView<'_> {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        match &self.slice {
            Some(slice) => slice,
            None => &[],
        }
    }
}
impl DerefMut for QueueWriteBufferView<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        match &mut self.slice {
            Some(slice) => slice,
            None => &mut [],
        }
    }
}
impl Drop for QueueWriteBufferView<'_> {
    fn drop(&mut self) {
        if let Some(slice) = self.slice.take() {
            self.queue.commit_buffer_write(self.buffer, self.offset, slice);
        }
    }
}

struct InvalidDx12Texture {
    hub: Weak<ErrorHub>,
    size: Extent3d,
    mip_level_count: u32,
    sample_count: u32,
    dimension: TextureDimension,
    format: TextureFormat,
    usage: TextureUsages,
}

#[derive(Clone)]
enum TextureKind {
    Valid(Dx12Texture),
    Invalid(Arc<InvalidDx12Texture>),
}

#[derive(Clone)]
pub struct Texture(TextureKind);

impl fmt::Debug for Texture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dx12ExportTexture")
            .field("valid", &self.raw_dx12().is_some())
            .field("size", &self.size())
            .field("format", &self.format())
            .finish()
    }
}
impl PartialEq for Texture {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (TextureKind::Valid(a), TextureKind::Valid(b)) => a.identity() == b.identity(),
            (TextureKind::Invalid(a), TextureKind::Invalid(b)) => {
                Weak::ptr_eq(&a.hub, &b.hub) && a.size == b.size
            }
            _ => false,
        }
    }
}
impl Eq for Texture {}

impl Texture {
    pub(super) fn valid(
        raw: Dx12Texture,
        heaps: &Arc<DescriptorHeaps>,
        hub: &Arc<ErrorHub>,
        counters: &Arc<Dx12Counters>,
        track_live: bool,
    ) -> Self {
        Self::try_valid(raw, heaps, hub, counters, track_live)
            .expect("Dx12Texture belongs to the calling device")
    }

    pub(super) fn try_valid(
        mut raw: Dx12Texture,
        heaps: &Arc<DescriptorHeaps>,
        hub: &Arc<ErrorHub>,
        counters: &Arc<Dx12Counters>,
        track_live: bool,
    ) -> Option<Self> {
        if raw.attach_export(heaps, hub, counters, track_live) {
            Some(Self(TextureKind::Valid(raw)))
        } else {
            None
        }
    }

    pub(super) fn invalid(
        hub: Arc<ErrorHub>,
        desc: &crate::types::TextureDescriptor<Label<'_>, &[TextureFormat]>,
    ) -> Self {
        Self(TextureKind::Invalid(Arc::new(InvalidDx12Texture {
            hub: Arc::downgrade(&hub),
            size: desc.size,
            mip_level_count: desc.mip_level_count.max(1),
            sample_count: desc.sample_count.max(1),
            dimension: desc.dimension,
            format: desc.format,
            usage: desc.usage,
        })))
    }

    #[inline] #[must_use] pub fn raw_dx12(&self) -> Option<&Dx12Texture> {
        match &self.0 { TextureKind::Valid(raw) => Some(raw), TextureKind::Invalid(_) => None }
    }
    #[inline] #[must_use] pub fn size(&self) -> Extent3d {
        match &self.0 { TextureKind::Valid(raw) => raw.size(), TextureKind::Invalid(inv) => inv.size }
    }
    #[inline] #[must_use] pub fn width(&self) -> u32 { self.size().width }
    #[inline] #[must_use] pub fn height(&self) -> u32 { self.size().height }
    #[inline] #[must_use] pub fn depth_or_array_layers(&self) -> u32 { self.size().depth_or_array_layers }
    #[inline] #[must_use] pub fn mip_level_count(&self) -> u32 {
        match &self.0 { TextureKind::Valid(raw) => raw.mip_level_count(), TextureKind::Invalid(inv) => inv.mip_level_count }
    }
    #[inline] #[must_use] pub fn sample_count(&self) -> u32 {
        match &self.0 { TextureKind::Valid(raw) => raw.sample_count(), TextureKind::Invalid(inv) => inv.sample_count }
    }
    #[inline] #[must_use] pub fn dimension(&self) -> TextureDimension {
        match &self.0 { TextureKind::Valid(raw) => raw.dimension(), TextureKind::Invalid(inv) => inv.dimension }
    }
    #[inline] #[must_use] pub fn format(&self) -> TextureFormat {
        match &self.0 { TextureKind::Valid(raw) => raw.format(), TextureKind::Invalid(inv) => inv.format }
    }
    #[inline] #[must_use] pub fn usage(&self) -> TextureUsages {
        match &self.0 { TextureKind::Valid(raw) => raw.usage(), TextureKind::Invalid(inv) => inv.usage }
    }

    #[must_use]
    pub fn set_next_copy_subrects(&self, rects: &[[u32; 4]]) -> bool {
        if let Some(raw) = self.raw_dx12() {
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
        let Some(raw) = self.raw_dx12() else {
            return TextureView { raw: None, texture: self.clone() };
        };
        match raw.create_view(desc) {
            Ok(mut v) => {
                if let Some(counters) = raw.counters.get() {
                    v.attach_live(Dx12Live::new(&counters.texture_views));
                }
                TextureView { raw: Some(v), texture: self.clone() }
            }
            Err(err) => {
                if let Some(hub) = raw.hub.get().and_then(Weak::upgrade) {
                    report_dx12_error(&hub, &err);
                }
                TextureView { raw: None, texture: self.clone() }
            }
        }
    }

    pub fn destroy(&self) {}
}

#[derive(Clone)]
pub struct TextureView {
    pub(crate) raw: Option<Dx12TextureView>,
    texture: Texture,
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
    pub(crate) layouts: Arc<[Option<BindGroupLayout>]>,
}
impl fmt::Debug for PipelineLayout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dx12ExportPipelineLayout").field("valid", &self.raw.is_some()).finish()
    }
}

#[derive(Clone)]
pub(crate) enum ShaderBacking {
    Module(Arc<Dx12ShaderModule>),
    StaticDxbc(&'static [u8]),
}
impl ShaderBacking {
    pub(super) fn as_shader_ref(&self) -> Dx12ShaderRef<'_> {
        match self {
            Self::Module(module) => Dx12ShaderRef::Module(module),
            Self::StaticDxbc(bytes) => Dx12ShaderRef::StaticDxbc(*bytes),
        }
    }
}
#[derive(Clone)]
pub struct ShaderModule {
    pub(crate) raw: Option<ShaderBacking>,
}
impl PartialEq for ShaderModule {
    fn eq(&self, other: &Self) -> bool {
        match (&self.raw, &other.raw) {
            (Some(ShaderBacking::Module(a)), Some(ShaderBacking::Module(b))) => Arc::ptr_eq(a, b),
            (Some(ShaderBacking::StaticDxbc(a)), Some(ShaderBacking::StaticDxbc(b))) => {
                a.as_ptr() == b.as_ptr() && a.len() == b.len()
            }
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
    pub(crate) fn from_module(module: Dx12ShaderModule) -> Self {
        Self { raw: Some(ShaderBacking::Module(Arc::new(module))) }
    }
    pub fn get_compilation_info(&self) -> core::future::Ready<CompilationInfo> {
        core::future::ready(CompilationInfo { messages: Vec::new() })
    }
}

/// Persistent DX12 pipeline cache backed by `ID3D12PipelineLibrary` when supported.
#[derive(Clone, Default)]
pub struct PipelineCache {
    pub(crate) raw: Option<Arc<Dx12PipelineCache>>,
}

impl fmt::Debug for PipelineCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dx12ExportPipelineCache")
            .field("valid", &self.raw.is_some())
            .finish()
    }
}

impl PipelineCache {
    #[must_use]
    pub fn get_data(&self) -> Option<Vec<u8>> {
        self.raw.as_deref().and_then(Dx12PipelineCache::get_data)
    }
}

pub(crate) struct RenderPipelineInner {
    pub(crate) raw: Option<Dx12RenderPipeline>,
    pub(crate) layouts: Arc<[Option<BindGroupLayout>]>,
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
        layouts: Arc<[Option<BindGroupLayout>]>,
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

pub(crate) struct ComputePipelineInner {
    pub(crate) raw: Option<Dx12ComputePipeline>,
    pub(crate) layouts: Arc<[Option<BindGroupLayout>]>,
}
#[derive(Clone)]
pub struct ComputePipeline(pub(crate) Arc<ComputePipelineInner>);
impl ComputePipeline {
    pub(crate) fn new(
        raw: Option<Dx12ComputePipeline>,
        layouts: Arc<[Option<BindGroupLayout>]>,
    ) -> Self {
        Self(Arc::new(ComputePipelineInner { raw, layouts }))
    }
    #[inline]
    pub(crate) fn raw(&self) -> Option<&Dx12ComputePipeline> {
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
impl fmt::Debug for ComputePipeline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dx12ExportComputePipeline").field("valid", &self.0.raw.is_some()).finish()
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
impl PartialEq for TextureView { fn eq(&self, o: &Self) -> bool { match (&self.raw, &o.raw) { (Some(a), Some(b)) => a.ptr_eq(b), (None, None) => true, _ => false } } }
impl Eq for TextureView {}
impl PartialEq for Sampler { fn eq(&self, o: &Self) -> bool { self.id == o.id } }
impl Eq for Sampler {}
impl PartialEq for BindGroupLayout { fn eq(&self, o: &Self) -> bool { self.id == o.id } }
impl Eq for BindGroupLayout {}
impl PartialEq for BindGroup { fn eq(&self, o: &Self) -> bool { opt_arc_eq(&self._live, &o._live) } }
impl Eq for BindGroup {}
impl PartialEq for PipelineLayout { fn eq(&self, o: &Self) -> bool { match (&self.raw, &o.raw) { (Some(a), Some(b)) => a.raw == b.raw, (None, None) => true, _ => false } } }
impl Eq for PipelineLayout {}
impl PartialEq for ComputePipeline { fn eq(&self, o: &Self) -> bool { match (&self.0.raw, &o.0.raw) { (Some(a), Some(b)) => a.raw == b.raw, (None, None) => true, _ => false } } }
impl Eq for ComputePipeline {}
impl PartialEq for QuerySet { fn eq(&self, o: &Self) -> bool { match (&self.raw, &o.raw) { (Some(a), Some(b)) => a.raw == b.raw, (None, None) => true, _ => false } } }
impl Eq for QuerySet {}
