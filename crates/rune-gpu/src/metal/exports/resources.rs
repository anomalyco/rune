//! Zero-vtable concrete Metal resource handles for `metal::exports`.

#![allow(unsafe_code)]

use core::fmt;
use core::ops::{Bound, Deref, DerefMut, Range, RangeBounds};
use std::sync::{Arc, Mutex};

use objc2_metal::{MTLPurgeableState, MTLResource};

use crate::types::{
    BufferAddress, BufferAsyncError, BufferSize, BufferUsages, CompilationInfo,
    ExternalTextureParams, Extent3d, Label, MapMode, MapRangeError, Origin3d, QueryType,
    TexelCopyTextureInfo, TextureAspect, TextureDimension, TextureFormat, TextureUsages,
    TextureViewDescriptor,
};

use super::super::cache::PipelineCache as RawPipelineCache;
use super::super::compute::ComputePipeline as RawComputePipeline;
use super::super::layout::{
    BindGroup as RawBindGroup, BindGroupLayout as RawBindGroupLayout,
    PipelineLayout as RawPipelineLayout,
};
use super::super::pipeline::RenderPipeline as RawRenderPipeline;
use super::super::query::QuerySet as RawQuerySet;
use super::super::resource::{
    MappedRange, MetalBuffer, MetalSampler, MetalTexture, MetalView,
};
use super::super::shader::ShaderModule as RawShaderModule;
use super::command::{BindingResource, BufferBinding};
use super::convert::{
    from_wgpu_buffer_usages, from_wgpu_extent, from_wgpu_texture_dim, from_wgpu_texture_format,
    from_wgpu_texture_usages, to_wgpu_texture_format,
};

pub(super) fn resolve_bounds<S: RangeBounds<BufferAddress>>(bounds: S, total: u64) -> Range<u64> {
    let start = match bounds.start_bound() {
        Bound::Included(&s) => s,
        Bound::Excluded(&s) => s.checked_add(1).expect("buffer slice start overflow"),
        Bound::Unbounded => 0,
    };
    let end = match bounds.end_bound() {
        Bound::Included(&e) => e.checked_add(1).expect("buffer slice end overflow"),
        Bound::Excluded(&e) => e,
        Bound::Unbounded => total,
    };
    assert!(
        start <= end && end <= total,
        "buffer slice {start}..{end} out of bounds for buffer of size {total}"
    );
    start..end
}

fn ranges_overlap(a: (u64, u64), b: (u64, u64)) -> bool {
    a.0 < b.1 && b.0 < a.1
}

#[derive(Default)]
pub(crate) struct MetalMapTracker {
    map_gen: u64,
    pending_map: bool,
    mapped: Option<(MapMode, Range<u64>)>,
    active_reads: Vec<(u64, u64)>,
    active_writes: Vec<(u64, u64)>,
}

impl MetalMapTracker {
    pub(crate) fn is_mapped_or_pending(&self) -> bool {
        self.mapped.is_some() || self.pending_map
    }
}

/// Zero-vtable concrete Metal buffer handle with sound non-overlapping mapped-range lease tracking.
#[derive(Clone)]
pub struct Buffer {
    pub(crate) raw: Arc<MetalBuffer>,
    pub(crate) map_tracker: Arc<Mutex<MetalMapTracker>>,
}

impl fmt::Debug for Buffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MetalExportBuffer").field("size", &self.size()).finish()
    }
}
impl PartialEq for Buffer {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.raw, &other.raw)
    }
}
impl Eq for Buffer {}

impl Buffer {
    pub(super) fn new(raw: MetalBuffer, mapped_at_creation: bool) -> Self {
        let size = raw.store.size();
        let tracker = MetalMapTracker {
            map_gen: 0,
            pending_map: false,
            mapped: mapped_at_creation.then_some((MapMode::Write, 0..size)),
            active_reads: Vec::new(),
            active_writes: Vec::new(),
        };
        Self {
            raw: Arc::new(raw),
            map_tracker: Arc::new(Mutex::new(tracker)),
        }
    }

    #[inline] #[must_use] pub fn size(&self) -> BufferAddress { self.raw.store.size() }
    #[inline] #[must_use] pub fn usage(&self) -> BufferUsages { from_wgpu_buffer_usages(self.raw.usage) }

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

    /// Returns `true` if this buffer is currently CPU-mapped or has a pending `map_async`.
    #[inline]
    pub(crate) fn is_mapped_or_pending(&self) -> bool {
        self.map_tracker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_mapped_or_pending()
    }

    pub fn unmap(&self) {
        let mut tracker = self.map_tracker.lock().unwrap_or_else(|e| e.into_inner());
        assert!(
            tracker.active_reads.is_empty() && tracker.active_writes.is_empty(),
            "Buffer::unmap called while mapped buffer views are still alive"
        );
        // P0-2: advance generation and clear pending_map to cancel any in-flight map_async.
        tracker.map_gen = tracker.map_gen.wrapping_add(1);
        tracker.pending_map = false;
        tracker.mapped = None;
    }

    pub fn destroy(&self) {
        let mut tracker = self.map_tracker.lock().unwrap_or_else(|e| e.into_inner());
        tracker.map_gen = tracker.map_gen.wrapping_add(1);
        tracker.pending_map = false;
        tracker.mapped = None;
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
        if !self.buffer.raw.store.is_valid() {
            callback(Err(BufferAsyncError));
            return;
        }
        let end = self.offset.saturating_add(self.size);
        let range = self.offset..end;
        let tracker = Arc::clone(&self.buffer.map_tracker);
        let my_gen = {
            let mut guard = tracker.lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_mapped_or_pending() {
                drop(guard);
                callback(Err(BufferAsyncError));
                return;
            }
            guard.map_gen = guard.map_gen.wrapping_add(1);
            guard.pending_map = true;
            guard.map_gen
        };
        self.buffer.raw.shared.map_after_work(Box::new(move |res| {
            let mapped_res = {
                let mut guard = tracker.lock().unwrap_or_else(|e| e.into_inner());
                if guard.map_gen != my_gen {
                    // Cancelled by `unmap()` or `destroy()` while pending (P0-2).
                    Err(BufferAsyncError)
                } else {
                    guard.pending_map = false;
                    match res {
                        Ok(()) if guard.mapped.is_none() => {
                            guard.mapped = Some((mode, range));
                            Ok(())
                        }
                        _ => Err(BufferAsyncError),
                    }
                }
            };
            callback(mapped_res);
        }));
    }

    pub fn get_mapped_range(&self) -> Result<BufferView, MapRangeError> {
        let end = self
            .offset
            .checked_add(self.size)
            .ok_or_else(|| MapRangeError("buffer range overflow".into()))?;
        let span = (self.offset, end);
        {
            let mut tracker = self.buffer.map_tracker.lock().unwrap_or_else(|e| e.into_inner());
            match &tracker.mapped {
                Some((_, r)) if self.offset >= r.start && end <= r.end => {}
                _ => return Err(MapRangeError("Metal buffer is not mapped for requested range".into())),
            }
            assert!(
                !tracker.active_writes.iter().any(|&w| ranges_overlap(w, span)),
                "overlapping read/write mapped range {span:?} on Metal buffer"
            );
            tracker.active_reads.push(span);
        }
        let Some(raw) = self.buffer.raw.store.current() else {
            let mut tracker = self.buffer.map_tracker.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(pos) = tracker.active_reads.iter().rposition(|&r| r == span) {
                tracker.active_reads.swap_remove(pos);
            }
            return Err(MapRangeError("Metal buffer allocation failed".into()));
        };
        Ok(BufferView {
            range: raw.range(self.offset..end),
            tracker: Arc::clone(&self.buffer.map_tracker),
            span,
        })
    }

    pub fn get_mapped_range_mut(&self) -> Result<BufferViewMut, MapRangeError> {
        let end = self
            .offset
            .checked_add(self.size)
            .ok_or_else(|| MapRangeError("buffer range overflow".into()))?;
        let span = (self.offset, end);
        {
            let mut tracker = self.buffer.map_tracker.lock().unwrap_or_else(|e| e.into_inner());
            match &tracker.mapped {
                Some((MapMode::Write, r)) if self.offset >= r.start && end <= r.end => {}
                _ => return Err(MapRangeError("Metal buffer is not write-mapped for requested range".into())),
            }
            assert!(
                !tracker.active_reads.iter().any(|&r| ranges_overlap(r, span))
                    && !tracker.active_writes.iter().any(|&w| ranges_overlap(w, span)),
                "overlapping mutable mapped range {span:?} on Metal buffer"
            );
            tracker.active_writes.push(span);
        }
        let Some(raw) = self.buffer.raw.store.current() else {
            let mut tracker = self.buffer.map_tracker.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(pos) = tracker.active_writes.iter().rposition(|&w| w == span) {
                tracker.active_writes.swap_remove(pos);
            }
            return Err(MapRangeError("Metal buffer allocation failed".into()));
        };
        Ok(BufferViewMut {
            range: raw.range(self.offset..end),
            tracker: Arc::clone(&self.buffer.map_tracker),
            span,
        })
    }
}

pub struct BufferView {
    range: MappedRange,
    tracker: Arc<Mutex<MetalMapTracker>>,
    span: (u64, u64),
}

impl Drop for BufferView {
    fn drop(&mut self) {
        let mut tracker = self.tracker.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = tracker.active_reads.iter().rposition(|&r| r == self.span) {
            tracker.active_reads.swap_remove(pos);
        }
    }
}

impl fmt::Debug for BufferView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MetalExportBufferView").field("len", &self.len()).finish()
    }
}

impl Deref for BufferView {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        match &self.range {
            // SAFETY: `MetalMapTracker` verified non-overlapping active mapping and pins `_raw`.
            MappedRange::Live { at, len, .. } => unsafe { core::slice::from_raw_parts(at.as_ptr(), *len) },
            MappedRange::Invalid(bytes) => bytes,
        }
    }
}

pub struct BufferViewMut {
    range: MappedRange,
    tracker: Arc<Mutex<MetalMapTracker>>,
    span: (u64, u64),
}

impl BufferViewMut {
    #[inline]
    pub fn slice<I: core::slice::SliceIndex<[u8], Output = [u8]>>(
        &mut self,
        bounds: I,
    ) -> crate::types::WriteOnly<'_, [u8]> {
        crate::types::WriteOnly::new(&mut self[bounds])
    }
}

impl Drop for BufferViewMut {
    fn drop(&mut self) {
        let mut tracker = self.tracker.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = tracker.active_writes.iter().rposition(|&w| w == self.span) {
            tracker.active_writes.swap_remove(pos);
        }
    }
}

impl fmt::Debug for BufferViewMut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MetalExportBufferViewMut").field("len", &self.len()).finish()
    }
}

impl Deref for BufferViewMut {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        match &self.range {
            // SAFETY: `MetalMapTracker` verified exclusive write lease and pins `_raw`.
            MappedRange::Live { at, len, .. } => unsafe { core::slice::from_raw_parts(at.as_ptr(), *len) },
            MappedRange::Invalid(bytes) => bytes,
        }
    }
}

impl DerefMut for BufferViewMut {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        match &mut self.range {
            // SAFETY: `MetalMapTracker` verified exclusive non-overlapping `MapMode::Write` lease
            // over `span`, and `_raw` keeps the backing `MTLBuffer` alive for `&mut self`.
            MappedRange::Live { at, len, .. } => unsafe { core::slice::from_raw_parts_mut(at.as_ptr(), *len) },
            MappedRange::Invalid(bytes) => bytes,
        }
    }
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
    #[inline] fn deref(&self) -> &[u8] { &self.bytes }
}
impl DerefMut for QueueWriteBufferView<'_> {
    #[inline] fn deref_mut(&mut self) -> &mut [u8] { &mut self.bytes }
}
impl Drop for QueueWriteBufferView<'_> {
    fn drop(&mut self) {
        self.queue.write_buffer(self.buffer, self.offset, &self.bytes);
    }
}

/// Zero-vtable concrete Metal texture handle.
#[derive(Clone)]
pub struct Texture {
    pub(crate) raw: Arc<MetalTexture>,
}

impl fmt::Debug for Texture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MetalExportTexture")
            .field("size", &self.size())
            .field("format", &self.format())
            .finish()
    }
}
impl PartialEq for Texture {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.raw, &other.raw)
    }
}
impl Eq for Texture {}

impl Texture {
    pub(super) fn new(raw: MetalTexture) -> Self {
        Self { raw: Arc::new(raw) }
    }

    #[inline] #[must_use] pub fn size(&self) -> Extent3d { from_wgpu_extent(self.raw.raw.size) }
    #[inline] #[must_use] pub fn width(&self) -> u32 { self.raw.raw.size.width }
    #[inline] #[must_use] pub fn height(&self) -> u32 { self.raw.raw.size.height }
    #[inline] #[must_use] pub fn depth_or_array_layers(&self) -> u32 { self.raw.raw.size.depth_or_array_layers }
    #[inline] #[must_use] pub fn mip_level_count(&self) -> u32 { self.raw.raw.mips }
    #[inline] #[must_use] pub fn sample_count(&self) -> u32 { self.raw.raw.sample_count }
    #[inline] #[must_use] pub fn dimension(&self) -> TextureDimension { from_wgpu_texture_dim(self.raw.raw.dimension) }
    #[inline] #[must_use] pub fn format(&self) -> TextureFormat { from_wgpu_texture_format(self.raw.raw.format) }
    #[inline] #[must_use] pub fn usage(&self) -> TextureUsages { from_wgpu_texture_usages(self.raw.raw.usage) }

    /// Sets the Metal resource purgeability state directly without `as_hal` / `as_custom`.
    pub fn set_purgeable(&self, state: crate::PurgeableState) -> bool {
        let Some(mtl) = self.raw.raw.raw.as_ref() else {
            return false;
        };
        let target = match state {
            crate::PurgeableState::KeepCurrent => MTLPurgeableState::KeepCurrent,
            crate::PurgeableState::NonVolatile => MTLPurgeableState::NonVolatile,
            crate::PurgeableState::Volatile => MTLPurgeableState::Volatile,
            crate::PurgeableState::Empty => MTLPurgeableState::Empty,
        };
        let prev = MTLResource::setPurgeableState(&**mtl, target);
        !matches!(
            (state, prev),
            (crate::PurgeableState::NonVolatile, MTLPurgeableState::Empty)
        )
    }

    #[must_use]
    pub fn as_image_copy(&self) -> TexelCopyTextureInfo<&Self> {
        TexelCopyTextureInfo { texture: self, mip_level: 0, origin: Origin3d::ZERO, aspect: TextureAspect::All }
    }

    #[must_use]
    pub fn create_view(&self, desc: &TextureViewDescriptor<Label<'_>>) -> TextureView {
        let t = &self.raw.raw;
        let format = desc.format.map(to_wgpu_texture_format).unwrap_or(t.format);
        let dimension = desc.dimension.map(|d| match d {
            crate::types::TextureViewDimension::D1 => wgpu::TextureViewDimension::D1,
            crate::types::TextureViewDimension::D2 => wgpu::TextureViewDimension::D2,
            crate::types::TextureViewDimension::D2Array => wgpu::TextureViewDimension::D2Array,
            crate::types::TextureViewDimension::Cube => wgpu::TextureViewDimension::Cube,
            crate::types::TextureViewDimension::CubeArray => wgpu::TextureViewDimension::CubeArray,
            crate::types::TextureViewDimension::D3 => wgpu::TextureViewDimension::D3,
        }).unwrap_or_else(|| t.view_dimension());
        let mips = desc.mip_level_count.unwrap_or_else(|| t.mips.saturating_sub(desc.base_mip_level)).max(1);
        let layers = desc.array_layer_count.unwrap_or_else(|| t.layers.saturating_sub(desc.base_array_layer)).max(1);
        let aspect = match desc.aspect {
            TextureAspect::All => wgpu::TextureAspect::All,
            TextureAspect::StencilOnly => wgpu::TextureAspect::StencilOnly,
            TextureAspect::DepthOnly => wgpu::TextureAspect::DepthOnly,
            TextureAspect::Plane0 => wgpu::TextureAspect::Plane0,
            TextureAspect::Plane1 => wgpu::TextureAspect::Plane1,
            TextureAspect::Plane2 => wgpu::TextureAspect::Plane2,
        };
        let view_raw = super::super::resource::ViewRaw {
            raw: t.raw.clone(),
            format,
            mtl_format: t.mtl_format,
            aspect,
            dimension,
            sample_count: t.sample_count,
            usage: t.usage,
            device_id: (!t.drawable)
                .then(|| self.raw.shared.as_deref().map(super::super::Shared::device_id))
                .flatten(),
            drawable: t.drawable,
            uses: t.uses.clone(),
            texture: t.needs_lazy_view().then(|| self.raw.raw.clone()),
            range: crate::lazy_init::SubresourceRange {
                base_mip: desc.base_mip_level,
                mips,
                base_layer: desc.base_array_layer,
                layers,
            },
            owner: t.owner.clone(),
        };
        TextureView { raw: Arc::new(MetalView {
                raw: super::super::pool::make_view_raw(self.raw.shared.as_deref(), view_raw),
                shared: self.raw.shared.clone(),
            }),
            texture: self.clone(),
        }
    }

    pub fn destroy(&self) {}
}

#[derive(Clone)]
pub struct TextureView {
    pub(crate) raw: Arc<MetalView>,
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
        f.write_str("MetalExportTextureView")
    }
}

#[derive(Clone)]
pub struct Sampler {
    pub(crate) raw: Arc<MetalSampler>,
}
impl fmt::Debug for Sampler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MetalExportSampler")
    }
}

#[derive(Clone)]
pub struct BindGroupLayout {
    pub(crate) raw: Arc<RawBindGroupLayout>,
}
impl fmt::Debug for BindGroupLayout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MetalExportBindGroupLayout")
    }
}

#[derive(Clone)]
pub struct BindGroup {
    pub(crate) raw: Option<Arc<RawBindGroup>>,
    pub(crate) buffers: Vec<Buffer>,
}
impl fmt::Debug for BindGroup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MetalExportBindGroup").field("valid", &self.raw.is_some()).finish()
    }
}

#[derive(Clone)]
pub struct PipelineLayout {
    pub(crate) raw: Option<Arc<RawPipelineLayout>>,
    pub(crate) layouts: Vec<Option<BindGroupLayout>>,
}
impl fmt::Debug for PipelineLayout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MetalExportPipelineLayout").field("valid", &self.raw.is_some()).finish()
    }
}

#[derive(Clone)]
pub struct ShaderModule {
    pub(crate) raw: Arc<RawShaderModule>,
}
impl PartialEq for ShaderModule {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.raw, &other.raw)
    }
}
impl Eq for ShaderModule {}
impl fmt::Debug for ShaderModule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MetalExportShaderModule")
    }
}
impl ShaderModule {
    #[inline]
    #[must_use]
    pub fn ready(&self) -> bool {
        self.raw.ready()
    }

    pub fn get_compilation_info(&self) -> core::future::Ready<CompilationInfo> {
        core::future::ready(CompilationInfo { messages: Vec::new() })
    }
}

#[derive(Clone)]
pub struct PipelineCache {
    pub(crate) raw: Arc<RawPipelineCache>,
}
impl fmt::Debug for PipelineCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MetalExportPipelineCache")
    }
}
impl PipelineCache {
    #[must_use]
    pub fn get_data(&self) -> Option<Vec<u8>> {
        wgpu::custom::PipelineCacheInterface::get_data(&*self.raw)
    }
}

pub(crate) struct RenderPipelineInner {
    pub(crate) raw: Option<Arc<RawRenderPipeline>>,
    pub(crate) layouts: Vec<Option<BindGroupLayout>>,
}
#[derive(Clone)]
pub struct RenderPipeline(pub(crate) Arc<RenderPipelineInner>);
impl PartialEq for RenderPipeline {
    fn eq(&self, other: &Self) -> bool { Arc::ptr_eq(&self.0, &other.0) }
}
impl Eq for RenderPipeline {}
impl RenderPipeline {
    pub(crate) fn new(raw: Option<Arc<RawRenderPipeline>>, layouts: Vec<Option<BindGroupLayout>>) -> Self {
        Self(Arc::new(RenderPipelineInner { raw, layouts }))
    }
    #[inline]
    pub(crate) fn raw(&self) -> Option<&Arc<RawRenderPipeline>> {
        self.0.raw.as_ref()
    }
    #[must_use]
    pub fn get_bind_group_layout(&self, index: u32) -> BindGroupLayout {
        self.0
            .layouts
            .get(index as usize)
            .and_then(Clone::clone)
            .unwrap_or_else(|| BindGroupLayout { raw: Arc::new(RawBindGroupLayout::invalid()) })
    }
}
impl fmt::Debug for RenderPipeline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MetalExportRenderPipeline").field("valid", &self.0.raw.is_some()).finish()
    }
}

#[derive(Clone)]
pub struct ComputePipeline {
    pub(crate) raw: Option<Arc<RawComputePipeline>>,
    pub(crate) layouts: Vec<Option<BindGroupLayout>>,
}
impl ComputePipeline {
    #[must_use]
    pub fn get_bind_group_layout(&self, index: u32) -> BindGroupLayout {
        self.layouts
            .get(index as usize)
            .and_then(Clone::clone)
            .unwrap_or_else(|| BindGroupLayout { raw: Arc::new(RawBindGroupLayout::invalid()) })
    }
}
impl fmt::Debug for ComputePipeline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MetalExportComputePipeline").field("valid", &self.raw.is_some()).finish()
    }
}

#[derive(Clone)]
pub struct QuerySet {
    pub(crate) raw: Arc<RawQuerySet>,
    pub(crate) ty: QueryType,
    pub(crate) count: u32,
}
impl fmt::Debug for QuerySet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MetalExportQuerySet")
            .field("ty", &self.ty)
            .field("count", &self.count)
            .finish()
    }
}

#[derive(Clone)]
pub struct ExternalTexture {
    pub(crate) params: ExternalTextureParams,
    pub(crate) planes: Vec<TextureView>,
    pub(crate) params_store: Option<Arc<super::super::store::Store>>,
}
impl ExternalTexture {
    pub fn destroy(&self) {}
    #[inline] #[must_use] pub const fn params(&self) -> &ExternalTextureParams { &self.params }
}

impl fmt::Debug for ExternalTexture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MetalExportExternalTexture")
            .field("planes", &self.planes.len())
            .finish()
    }
}
fn opt_arc_eq<T>(a: &Option<Arc<T>>, b: &Option<Arc<T>>) -> bool {
    match (a, b) { (Some(x), Some(y)) => Arc::ptr_eq(x, y), (None, None) => true, _ => false }
}
impl PartialEq for TextureView { fn eq(&self, o: &Self) -> bool { Arc::ptr_eq(&self.raw, &o.raw) } }
impl Eq for TextureView {}
impl PartialEq for Sampler { fn eq(&self, o: &Self) -> bool { Arc::ptr_eq(&self.raw, &o.raw) } }
impl Eq for Sampler {}
impl PartialEq for BindGroupLayout { fn eq(&self, o: &Self) -> bool { Arc::ptr_eq(&self.raw, &o.raw) } }
impl Eq for BindGroupLayout {}
impl PartialEq for BindGroup { fn eq(&self, o: &Self) -> bool { opt_arc_eq(&self.raw, &o.raw) } }
impl Eq for BindGroup {}
impl PartialEq for PipelineLayout { fn eq(&self, o: &Self) -> bool { opt_arc_eq(&self.raw, &o.raw) } }
impl Eq for PipelineLayout {}
impl PartialEq for ComputePipeline { fn eq(&self, o: &Self) -> bool { opt_arc_eq(&self.raw, &o.raw) } }
impl Eq for ComputePipeline {}
impl PartialEq for QuerySet { fn eq(&self, o: &Self) -> bool { Arc::ptr_eq(&self.raw, &o.raw) } }
impl Eq for QuerySet {}
