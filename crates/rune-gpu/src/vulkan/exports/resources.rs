//! Concrete zero-vtable resource handles for `vulkan::exports`.

use core::fmt;
use core::ops::{Bound, Deref, DerefMut, Range, RangeBounds};
use std::sync::Arc;

use super::super::vk_ffi as vk;

use crate::error_hub::ErrorHub;
use crate::types::{
    BufferAddress, BufferAsyncError, BufferSize, BufferUsages, COPY_BUFFER_ALIGNMENT,
    CompilationInfo, Extent3d, Label,
    MapMode, MapRangeError, Origin3d, QueryType, TexelCopyTextureInfo, TextureAspect,
    TextureDimension, TextureFormat, TextureUsages, TextureViewDescriptor,
};

use super::super::{VulkanError, check_same_device};
use super::super::descriptors::{
    VulkanBindGroup, VulkanBindGroupLayout, VulkanPipelineLayout, VulkanSampler, VulkanTextureView,
};
use super::super::device::{VulkanDeviceShared, VulkanTexture};
use super::super::pipeline::{
    VulkanComputePipeline, VulkanPipelineCache, VulkanRenderPipeline, VulkanShaderModule,
};
use super::super::query::{VulkanExternalTexture, VulkanQuerySet};
use super::super::readback::{MappedLease, MappedLeaseMut, UploadRef, UploadSliceGuard, VulkanBuffer};
use super::command::{BindingResource, BufferBinding};
use super::shader::ShaderModuleInner;

pub(super) fn report_vk_error(hub: &ErrorHub, err: &VulkanError) {
    report_vk_error_for(hub, None, err);
}

/// Like [`report_vk_error`], prefixing the message with `label` when non-empty so failures on
/// distinct resources stay identifiable and do not collapse under per-message deduplication.
pub(super) fn report_vk_error_for(hub: &ErrorHub, label: Option<&str>, err: &VulkanError) {
    let message = match label {
        Some(label) if !label.is_empty() => format!("{label}: {err}"),
        _ => err.to_string(),
    };
    match err {
        VulkanError::OutOfMemory => hub.report_oom(message),
        VulkanError::InvalidArgument(_)
        | VulkanError::Unsupported(_)
        | VulkanError::BufferMapped
        | VulkanError::WrongSubmissionIndex { .. } => hub.report_validation(message),
        VulkanError::DeviceLost => {
            hub.mark_lost_now(crate::types::DeviceLostReason::Unknown, message);
        }
        VulkanError::Loader(_)
        | VulkanError::Vulkan { .. }
        | VulkanError::Shader(_)
        | VulkanError::Surface(_) => hub.report_internal(message),
    }
}

/// Reports a `create_texture` error, naming the requested format and `sample_count` when the
/// adapter does not support that multisample count.
pub(super) fn report_texture_error(
    hub: &ErrorHub,
    desc: &crate::types::TextureDescriptor<Label<'_>, &[TextureFormat]>,
    err: &VulkanError,
) {
    if matches!(
        err,
        VulkanError::Unsupported(msg)
            if *msg == super::super::format_features::UNSUPPORTED_SAMPLE_COUNT_ERR
    ) {
        hub.report_validation(super::super::format_features::format_unsupported_sample_count_error(
            desc.label,
            desc.format,
            desc.sample_count,
        ));
        return;
    }
    report_vk_error_for(hub, desc.label, err);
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
    Valid(VulkanBuffer),
    Invalid { hub: Arc<ErrorHub>, size: u64, usage: BufferUsages },
}

/// Concrete infallible Vulkan buffer handle (inert when creation failed into an error scope).
#[derive(Clone)]
pub struct Buffer(BufferKind);

impl fmt::Debug for Buffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VulkanExportBuffer")
            .field("valid", &self.raw_vulkan().is_some())
            .field("size", &self.size())
            .finish()
    }
}
impl PartialEq for Buffer {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (BufferKind::Valid(a), BufferKind::Valid(b)) => Arc::ptr_eq(&a.inner, &b.inner),
            (
                BufferKind::Invalid { hub: a_hub, size: a_size, .. },
                BufferKind::Invalid { hub: b_hub, size: b_size, .. },
            ) => Arc::ptr_eq(a_hub, b_hub) && a_size == b_size,
            _ => false,
        }
    }
}
impl Eq for Buffer {}

impl Buffer {
    pub(super) fn valid(raw: VulkanBuffer) -> Self {
        Self(BufferKind::Valid(raw))
    }

    #[cold]
    #[inline(never)]
    pub(super) fn invalid(hub: Arc<ErrorHub>, size: u64, usage: BufferUsages) -> Self {
        Self(BufferKind::Invalid { hub, size, usage })
    }

    #[inline] #[must_use] pub fn size(&self) -> BufferAddress {
        match &self.0 { BufferKind::Valid(raw) => raw.size(), BufferKind::Invalid { size, .. } => *size }
    }
    #[inline] #[must_use] pub fn usage(&self) -> BufferUsages {
        match &self.0 { BufferKind::Valid(raw) => raw.usage(), BufferKind::Invalid { usage, .. } => *usage }
    }
    #[inline] #[must_use] pub fn raw_vulkan(&self) -> Option<&VulkanBuffer> {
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
        callback: impl FnOnce(Result<(), BufferAsyncError>) + Send + Sync + 'static,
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
        if let Some(raw) = self.raw_vulkan() {
            if let Err(err) = raw.unmap() {
                report_vk_error(&raw.inner.shared.error_hub, &err);
            }
        }
    }

    pub fn destroy(&self) {
        if let Some(raw) = self.raw_vulkan() {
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
        callback: impl FnOnce(Result<(), BufferAsyncError>) + Send + Sync + 'static,
    ) {
        let Some(raw) = self.buffer.raw_vulkan() else {
            callback(Err(BufferAsyncError));
            return;
        };
        let end = self.offset.saturating_add(self.size);
        raw.map_async_range(mode, self.offset..end, Box::new(callback));
    }

    pub fn get_mapped_range(&self) -> Result<BufferView, MapRangeError> {
        let raw = self
            .buffer
            .raw_vulkan()
            .ok_or_else(|| MapRangeError("invalid Vulkan buffer".into()))?;
        let end = self
            .offset
            .checked_add(self.size)
            .ok_or_else(|| MapRangeError("buffer range overflow".into()))?;
        let lease = raw
            .get_mapped_range(self.offset..end)
            .map_err(|e| MapRangeError(e.to_string()))?;
        Ok(BufferView { lease })
    }

    pub fn get_mapped_range_mut(&self) -> Result<BufferViewMut, MapRangeError> {
        let raw = self
            .buffer
            .raw_vulkan()
            .ok_or_else(|| MapRangeError("invalid Vulkan buffer".into()))?;
        let end = self
            .offset
            .checked_add(self.size)
            .ok_or_else(|| MapRangeError("buffer range overflow".into()))?;
        let lease = raw
            .get_mapped_range_mut(self.offset..end)
            .map_err(|e| MapRangeError(e.to_string()))?;
        Ok(BufferViewMut { lease })
    }
}

pub struct BufferView {
    lease: MappedLease,
}

impl fmt::Debug for BufferView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VulkanBufferView").field("len", &self.lease.len()).finish()
    }
}

impl Deref for BufferView {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        &self.lease
    }
}

pub struct BufferViewMut {
    lease: MappedLeaseMut,
}

impl BufferViewMut {
    #[inline]
    pub fn slice<I: core::slice::SliceIndex<[u8], Output = [u8]>>(
        &mut self,
        bounds: I,
    ) -> crate::types::WriteOnly<'_, [u8]> {
        crate::types::WriteOnly::new(&mut self.lease[bounds])
    }
}

impl fmt::Debug for BufferViewMut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VulkanBufferViewMut").field("len", &self.lease.len()).finish()
    }
}

impl Deref for BufferViewMut {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        &self.lease
    }
}

impl DerefMut for BufferViewMut {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.lease
    }
}

fn validate_write_buffer_with(
    shared: &Arc<VulkanDeviceShared>,
    raw: &VulkanBuffer,
    offset: BufferAddress,
    bytes: u64,
) -> Result<(), VulkanError> {
    check_same_device(shared, &raw.inner.shared)?;
    if !raw.usage().contains(BufferUsages::COPY_DST) {
        return Err(VulkanError::InvalidArgument("write_buffer destination lacks COPY_DST"));
    }
    if !offset.is_multiple_of(COPY_BUFFER_ALIGNMENT)
        || !bytes.is_multiple_of(COPY_BUFFER_ALIGNMENT)
    {
        return Err(VulkanError::InvalidArgument(
            "write_buffer offset and size must be 4-byte aligned",
        ));
    }
    if raw.inner.is_mapped_or_pending() {
        return Err(VulkanError::BufferMapped);
    }
    Ok(())
}

/// Staging write view returned by `Queue::write_buffer_with`, committing on drop.
pub struct QueueWriteBufferView<'a> {
    queue: &'a super::Queue,
    buffer: &'a Buffer,
    offset: BufferAddress,
    staged: Option<(UploadRef, UploadSliceGuard<'a>)>,
}

impl<'a> QueueWriteBufferView<'a> {
    pub(super) fn new(
        queue: &'a super::Queue,
        buffer: &'a Buffer,
        offset: BufferAddress,
        size: BufferSize,
    ) -> Option<Self> {
        let bytes = size.get();
        if usize::try_from(bytes).ok().is_none_or(|n| n > isize::MAX as usize)
            || offset.checked_add(bytes).is_none_or(|end| end > buffer.size())
        {
            return None;
        }
        let raw = buffer.raw_vulkan()?;
        if raw.inner.is_destroyed() {
            return None;
        }
        let shared = &queue.0.shared;
        if shared.is_lost() || shared.error_hub.is_destroyed_or_lost() {
            super::super::sync::discard_pending_writes_shared(shared);
            return None;
        }
        if let Err(err) = validate_write_buffer_with(shared, raw, offset, bytes) {
            report_vk_error(&shared.error_hub, &err);
            return None;
        }
        match queue.0.alloc_buffer_write(bytes) {
            Ok(staged) => Some(Self { queue, buffer, offset, staged: Some(staged) }),
            Err(err) => {
                report_vk_error(&shared.error_hub, &err);
                None
            }
        }
    }
}

impl Deref for QueueWriteBufferView<'_> {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        match &self.staged {
            Some((_, slice)) => slice,
            None => &[],
        }
    }
}

impl DerefMut for QueueWriteBufferView<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        match &mut self.staged {
            Some((_, slice)) => slice,
            None => &mut [],
        }
    }
}

impl Drop for QueueWriteBufferView<'_> {
    fn drop(&mut self) {
        let Some((uref, slice)) = self.staged.take() else { return };
        let Some(raw) = self.buffer.raw_vulkan() else { return };
        if raw.inner.is_destroyed() {
            return;
        }
        let shared = &self.queue.0.shared;
        if shared.is_lost() || shared.error_hub.is_destroyed_or_lost() {
            drop(slice);
            drop(uref);
            super::super::sync::discard_pending_writes_shared(shared);
            return;
        }
        if raw.inner.is_mapped_or_pending() {
            drop(slice);
            drop(uref);
            report_vk_error(&shared.error_hub, &VulkanError::BufferMapped);
            return;
        }
        if let Err(err) = self.queue.0.commit_buffer_write(raw, self.offset, uref, slice) {
            report_vk_error(&shared.error_hub, &err);
        }
    }
}

struct InvalidVulkanTexture {
    hub: Arc<ErrorHub>,
    size: Extent3d,
    mip_level_count: u32,
    sample_count: u32,
    dimension: TextureDimension,
    format: TextureFormat,
    usage: TextureUsages,
}

#[derive(Clone)]
enum TextureKind {
    Valid(VulkanTexture),
    Invalid(Arc<InvalidVulkanTexture>),
}

#[derive(Clone)]
pub struct Texture(TextureKind);

impl fmt::Debug for Texture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VulkanExportTexture")
            .field("valid", &self.raw_vulkan().is_some())
            .field("size", &self.size())
            .field("format", &self.format())
            .finish()
    }
}
impl PartialEq for Texture {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (TextureKind::Valid(a), TextureKind::Valid(b)) => Arc::ptr_eq(&a.inner, &b.inner),
            (TextureKind::Invalid(a), TextureKind::Invalid(b)) => {
                Arc::ptr_eq(&a.hub, &b.hub) && a.size == b.size
            }
            _ => false,
        }
    }
}
impl Eq for Texture {}

impl Texture {
    pub(super) fn valid(raw: VulkanTexture) -> Self {
        Self(TextureKind::Valid(raw))
    }

    #[cold]
    #[inline(never)]
    pub(super) fn invalid(
        hub: Arc<ErrorHub>,
        desc: &crate::types::TextureDescriptor<Label<'_>, &[TextureFormat]>,
    ) -> Self {
        Self(TextureKind::Invalid(Arc::new(InvalidVulkanTexture {
            hub,
            size: desc.size,
            mip_level_count: desc.mip_level_count.max(1),
            sample_count: desc.sample_count.max(1),
            dimension: desc.dimension,
            format: desc.format,
            usage: desc.usage,
        })))
    }

    #[inline] #[must_use] pub fn raw_vulkan(&self) -> Option<&VulkanTexture> {
        match &self.0 { TextureKind::Valid(raw) => Some(raw), TextureKind::Invalid(_) => None }
    }
    #[inline] #[must_use] pub fn raw_vk_image(&self) -> Option<vk::Image> { self.raw_vulkan().map(VulkanTexture::raw) }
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
    pub fn as_image_copy(&self) -> TexelCopyTextureInfo<&Self> {
        TexelCopyTextureInfo { texture: self, mip_level: 0, origin: Origin3d::ZERO, aspect: TextureAspect::All }
    }

    #[must_use]
    pub fn create_view(&self, desc: &TextureViewDescriptor<Label<'_>>) -> TextureView {
        let Some(raw) = self.raw_vulkan() else {
            return TextureView { raw: None, texture: self.clone() };
        };
        match raw.create_view(desc) {
            Ok(v) => TextureView { raw: Some(v), texture: self.clone() },
            Err(err) => {
                report_vk_error(&raw.inner.shared.error_hub, &err);
                TextureView { raw: None, texture: self.clone() }
            }
        }
    }

    pub fn destroy(&self) {
        if let Some(raw) = self.raw_vulkan() {
            raw.destroy();
        }
    }
}

#[derive(Clone)]
pub struct TextureView {
    pub(crate) raw: Option<VulkanTextureView>,
    texture: Texture,
}
impl TextureView {
    #[inline]
    #[must_use]
    pub(super) fn from_raw(raw: VulkanTextureView, texture: Texture) -> Self {
        Self { raw: Some(raw), texture }
    }

    #[inline]
    #[must_use]
    pub fn texture(&self) -> &Texture {
        &self.texture
    }
}
impl fmt::Debug for TextureView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VulkanExportTextureView").field("valid", &self.raw.is_some()).finish()
    }
}

#[derive(Clone)]
pub struct Sampler {
    pub(crate) raw: Option<VulkanSampler>,
}
impl fmt::Debug for Sampler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VulkanExportSampler").field("valid", &self.raw.is_some()).finish()
    }
}

#[derive(Clone)]
pub struct BindGroupLayout {
    pub(crate) raw: Option<Arc<VulkanBindGroupLayout>>,
}
impl fmt::Debug for BindGroupLayout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VulkanExportBindGroupLayout").field("valid", &self.raw.is_some()).finish()
    }
}

#[derive(Clone)]
pub struct BindGroup {
    pub(crate) raw: Option<VulkanBindGroup>,
}
impl fmt::Debug for BindGroup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VulkanExportBindGroup").field("valid", &self.raw.is_some()).finish()
    }
}

#[derive(Clone)]
pub struct PipelineLayout {
    pub(crate) raw: Option<Arc<VulkanPipelineLayout>>,
    pub(crate) layouts: Arc<[Option<BindGroupLayout>]>,
}
impl fmt::Debug for PipelineLayout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VulkanExportPipelineLayout").field("valid", &self.raw.is_some()).finish()
    }
}

#[derive(Clone)]
pub struct ShaderModule {
    pub(crate) inner: Option<Arc<ShaderModuleInner>>,
}
impl PartialEq for ShaderModule {
    fn eq(&self, other: &Self) -> bool {
        match (&self.inner, &other.inner) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        }
    }
}
impl Eq for ShaderModule {}
impl fmt::Debug for ShaderModule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VulkanExportShaderModule").field("valid", &self.is_valid()).finish()
    }
}
impl ShaderModule {
    #[inline]
    pub(crate) const fn invalid() -> Self {
        Self { inner: None }
    }
    #[inline]
    pub(crate) fn from_inner(inner: ShaderModuleInner) -> Self {
        Self { inner: Some(Arc::new(inner)) }
    }
    #[inline]
    pub(crate) fn from_raw_spv(module: VulkanShaderModule) -> Self {
        Self::from_inner(ShaderModuleInner::RawSpv(Arc::new(module)))
    }
    #[inline]
    pub(crate) fn is_valid(&self) -> bool {
        self.inner.as_deref().is_some_and(ShaderModuleInner::is_valid)
    }
    pub fn get_compilation_info(&self) -> core::future::Ready<CompilationInfo> {
        core::future::ready(CompilationInfo { messages: Vec::new() })
    }
}

#[derive(Clone)]
pub struct PipelineCache {
    pub(crate) raw: Option<Arc<VulkanPipelineCache>>,
}
impl fmt::Debug for PipelineCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VulkanExportPipelineCache").field("valid", &self.raw.is_some()).finish()
    }
}
impl PipelineCache {
    #[must_use]
    pub fn get_data(&self) -> Option<Vec<u8>> {
        self.raw.as_ref().and_then(|c| c.get_data().ok())
    }
}

pub(crate) struct RenderPipelineInner {
    pub(crate) raw: Option<VulkanRenderPipeline>,
    pub(crate) layouts: Arc<[Option<BindGroupLayout>]>,
}
#[derive(Clone)]
pub struct RenderPipeline(pub(crate) Arc<RenderPipelineInner>);
impl PartialEq for RenderPipeline {
    fn eq(&self, other: &Self) -> bool { Arc::ptr_eq(&self.0, &other.0) }
}
impl Eq for RenderPipeline {}
impl RenderPipeline {
    pub(crate) fn new(raw: Option<VulkanRenderPipeline>, layouts: Arc<[Option<BindGroupLayout>]>) -> Self {
        Self(Arc::new(RenderPipelineInner { raw, layouts }))
    }
    #[inline]
    pub(crate) fn raw(&self) -> Option<&VulkanRenderPipeline> {
        self.0.raw.as_ref()
    }
    #[must_use]
    pub fn get_bind_group_layout(&self, index: u32) -> BindGroupLayout {
        self.0
            .layouts
            .get(index as usize)
            .and_then(Clone::clone)
            .unwrap_or(BindGroupLayout { raw: None })
    }
}
impl fmt::Debug for RenderPipeline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VulkanExportRenderPipeline").field("valid", &self.0.raw.is_some()).finish()
    }
}

#[derive(Clone)]
pub struct ComputePipeline {
    pub(crate) raw: Option<VulkanComputePipeline>,
    pub(crate) layouts: Arc<[Option<BindGroupLayout>]>,
}
impl ComputePipeline {
    #[must_use]
    pub fn get_bind_group_layout(&self, index: u32) -> BindGroupLayout {
        self.layouts
            .get(index as usize)
            .and_then(Clone::clone)
            .unwrap_or(BindGroupLayout { raw: None })
    }
}
impl fmt::Debug for ComputePipeline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VulkanExportComputePipeline").field("valid", &self.raw.is_some()).finish()
    }
}

#[derive(Clone)]
pub struct QuerySet {
    pub(crate) raw: Option<VulkanQuerySet>,
    pub(crate) ty: QueryType,
    pub(crate) count: u32,
}
impl fmt::Debug for QuerySet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VulkanExportQuerySet")
            .field("valid", &self.raw.is_some())
            .field("ty", &self.ty)
            .field("count", &self.count)
            .finish()
    }
}

#[derive(Clone)]
pub struct ExternalTexture {
    pub(crate) raw: Option<VulkanExternalTexture>,
}
impl ExternalTexture {
    pub fn destroy(&self) {}
}
impl fmt::Debug for ExternalTexture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VulkanExportExternalTexture").field("valid", &self.raw.is_some()).finish()
    }
}
fn opt_arc_eq<T>(a: &Option<Arc<T>>, b: &Option<Arc<T>>) -> bool {
    match (a, b) { (Some(x), Some(y)) => Arc::ptr_eq(x, y), (None, None) => true, _ => false }
}
impl PartialEq for TextureView { fn eq(&self, o: &Self) -> bool { match (&self.raw, &o.raw) { (Some(x), Some(y)) => Arc::ptr_eq(&x.inner, &y.inner), (None, None) => true, _ => false } } }
impl Eq for TextureView {}
impl PartialEq for Sampler { fn eq(&self, o: &Self) -> bool { match (&self.raw, &o.raw) { (Some(x), Some(y)) => Arc::ptr_eq(&x.inner, &y.inner), (None, None) => true, _ => false } } }
impl Eq for Sampler {}
impl PartialEq for BindGroupLayout { fn eq(&self, o: &Self) -> bool { opt_arc_eq(&self.raw, &o.raw) } }
impl Eq for BindGroupLayout {}
impl PartialEq for BindGroup { fn eq(&self, o: &Self) -> bool { match (&self.raw, &o.raw) { (Some(x), Some(y)) => Arc::ptr_eq(&x.inner, &y.inner), (None, None) => true, _ => false } } }
impl Eq for BindGroup {}
impl PartialEq for PipelineLayout { fn eq(&self, o: &Self) -> bool { opt_arc_eq(&self.raw, &o.raw) } }
impl Eq for PipelineLayout {}
impl PartialEq for ComputePipeline { fn eq(&self, o: &Self) -> bool { match (&self.raw, &o.raw) { (Some(x), Some(y)) => Arc::ptr_eq(&x.inner, &y.inner), (None, None) => true, _ => false } } }
impl Eq for ComputePipeline {}
impl PartialEq for QuerySet { fn eq(&self, o: &Self) -> bool { match (&self.raw, &o.raw) { (Some(x), Some(y)) => Arc::ptr_eq(&x.inner, &y.inner), (None, None) => true, _ => false } } }
impl Eq for QuerySet {}
