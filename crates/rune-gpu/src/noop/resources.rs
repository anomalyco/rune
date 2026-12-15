//! Pure-Rust backing resources (`Vec<u8>` buffers, textures, views, samplers, pipelines, queries)
//! for the headless `noop` GPU backend.

use core::fmt;
use core::ops::{Bound, Deref, DerefMut, Range, RangeBounds};
use core::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::types::{
    BufferAddress, BufferAsyncError, BufferDescriptor, BufferSize, BufferUsages, Extent3d,
    MapMode, MapRangeError, Origin3d, QueryType, TexelCopyTextureInfo, TextureAspect,
    TextureDescriptor, TextureDimension, TextureFormat, TextureUsages, TextureViewDescriptor,
    TextureViewDimension,
};

use super::{NoopDeviceInner, PendingCallback};

/// RAII live-resource counter guard backing `Device::get_internal_counters()`.
#[derive(Debug)]
pub(crate) struct LiveCounter(Arc<AtomicIsize>);

impl LiveCounter {
    pub(crate) fn new(counter: &Arc<AtomicIsize>) -> Self {
        counter.fetch_add(1, Ordering::Relaxed);
        Self(Arc::clone(counter))
    }
}

impl Drop for LiveCounter {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MapState {
    Unmapped,
    Pending { generation: u64, mode: MapMode, range: Range<u64> },
    Mapped { generation: u64, mode: MapMode, range: Range<u64> },
}

pub(crate) struct BufferInner {
    pub(crate) device: Arc<NoopDeviceInner>,
    pub(crate) data: Mutex<Vec<u8>>,
    pub(crate) size: u64,
    pub(crate) usage: BufferUsages,
    pub(crate) valid: AtomicBool,
    pub(crate) map_gen: AtomicU64,
    pub(crate) map_state: Mutex<MapState>,
    pub(crate) destroyed: AtomicBool,
    _live: LiveCounter,
}

/// Pure-Rust `Vec<u8>`-backed buffer handle for headless staging and readback tests.
#[derive(Clone)]
pub struct NoopBuffer {
    pub(crate) inner: Arc<BufferInner>,
}

impl fmt::Debug for NoopBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NoopBuffer")
            .field("size", &self.inner.size)
            .field("usage", &self.inner.usage)
            .finish()
    }
}

impl PartialEq for NoopBuffer {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}
impl Eq for NoopBuffer {}

impl NoopBuffer {
    pub(crate) fn new(device: &Arc<NoopDeviceInner>, desc: &BufferDescriptor<crate::types::Label<'_>>) -> Self {
        let (bytes, valid) = match usize::try_from(desc.size) {
            Ok(len) => {
                #[allow(clippy::slow_vector_initialization)]
                let mut v = Vec::new();
                if v.try_reserve_exact(len).is_ok() {
                    v.resize(len, 0u8);
                    (v, true)
                } else {
                    device.hub.report_oom(format!(
                        "NoopBuffer: failed to allocate {} bytes", desc.size
                    ));
                    (Vec::new(), false)
                }
            }
            Err(_) => {
                device.hub.report_oom(format!(
                    "NoopBuffer: requested size {} exceeds host address space", desc.size
                ));
                (Vec::new(), false)
            }
        };
        let initial_state = if valid && desc.mapped_at_creation {
            MapState::Mapped {
                generation: 1,
                mode: MapMode::Write,
                range: 0..desc.size,
            }
        } else {
            MapState::Unmapped
        };
        Self {
            inner: Arc::new(BufferInner {
                device: Arc::clone(device),
                data: Mutex::new(bytes),
                size: desc.size,
                usage: desc.usage,
                valid: AtomicBool::new(valid),
                map_gen: AtomicU64::new(if valid && desc.mapped_at_creation { 1 } else { 0 }),
                map_state: Mutex::new(initial_state),
                destroyed: AtomicBool::new(false),
                _live: LiveCounter::new(&device.counters.buffers),
            }),
        }
    }

    #[inline]
    #[must_use]
    pub fn size(&self) -> BufferAddress {
        self.inner.size
    }

    #[inline]
    #[must_use]
    pub fn usage(&self) -> BufferUsages {
        self.inner.usage
    }

    #[must_use]
    pub fn slice<S: RangeBounds<BufferAddress>>(&self, bounds: S) -> NoopBufferSlice<'_> {
        let range = resolve_bounds(bounds, self.inner.size);
        NoopBufferSlice {
            buffer: self,
            offset: range.start,
            size: range.end.saturating_sub(range.start),
        }
    }

    #[must_use]
    pub fn as_entire_binding(&self) -> super::command::BindingResource<'_> {
        super::command::BindingResource::Buffer(self.as_entire_buffer_binding())
    }

    #[must_use]
    pub fn as_entire_buffer_binding(&self) -> super::command::BufferBinding<'_> {
        super::command::BufferBinding {
            buffer: self,
            offset: 0,
            size: BufferSize::new(self.inner.size),
        }
    }

    pub fn map_async<S: RangeBounds<BufferAddress>>(
        &self,
        mode: MapMode,
        bounds: S,
        callback: impl FnOnce(Result<(), BufferAsyncError>) + crate::types::WasmNotSend + 'static,
    ) {
        self.slice(bounds).map_async(mode, callback);
    }

    pub fn get_mapped_range<S: RangeBounds<BufferAddress>>(
        &self,
        bounds: S,
    ) -> Result<NoopBufferView, MapRangeError> {
        self.slice(bounds).get_mapped_range()
    }

    pub fn get_mapped_range_mut<S: RangeBounds<BufferAddress>>(
        &self,
        bounds: S,
    ) -> Result<NoopBufferViewMut, MapRangeError> {
        self.slice(bounds).get_mapped_range_mut()
    }

    pub fn unmap(&self) {
        self.inner.map_gen.fetch_add(1, Ordering::AcqRel);
        let mut st = self.inner.map_state.lock().unwrap_or_else(|e| e.into_inner());
        *st = MapState::Unmapped;
    }

    pub fn destroy(&self) {
        self.inner.destroyed.store(true, Ordering::Release);
        self.inner.map_gen.fetch_add(1, Ordering::AcqRel);
        let mut st = self.inner.map_state.lock().unwrap_or_else(|e| e.into_inner());
        *st = MapState::Unmapped;
    }

    pub(crate) fn write_bytes(&self, offset: u64, src: &[u8]) {
        if self.inner.destroyed.load(Ordering::Acquire) || src.is_empty() {
            return;
        }
        let Ok(start) = usize::try_from(offset) else {
            return;
        };
        let Some(end) = start.checked_add(src.len()) else {
            return;
        };
        let mut guard = self.inner.data.lock().unwrap_or_else(|e| e.into_inner());
        if end <= guard.len() {
            guard[start..end].copy_from_slice(src);
        }
    }

    pub(crate) fn clear_bytes(&self, offset: u64, size: u64) {
        if self.inner.destroyed.load(Ordering::Acquire) || size == 0 {
            return;
        }
        let Ok(start) = usize::try_from(offset) else {
            return;
        };
        let Ok(len) = usize::try_from(size) else {
            return;
        };
        let Some(end) = start.checked_add(len) else {
            return;
        };
        let mut guard = self.inner.data.lock().unwrap_or_else(|e| e.into_inner());
        if end <= guard.len() {
            guard[start..end].fill(0);
        }
    }
}

pub(crate) fn resolve_bounds<S: RangeBounds<BufferAddress>>(bounds: S, total: u64) -> Range<u64> {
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

/// Borrowed subrange of a [`NoopBuffer`].
#[derive(Clone, Copy, Debug)]
pub struct NoopBufferSlice<'a> {
    pub(crate) buffer: &'a NoopBuffer,
    pub(crate) offset: BufferAddress,
    pub(crate) size: BufferAddress,
}

impl<'a> NoopBufferSlice<'a> {
    #[inline]
    #[must_use]
    pub fn buffer(&self) -> &'a NoopBuffer {
        self.buffer
    }

    #[inline]
    #[must_use]
    pub fn offset(&self) -> BufferAddress {
        self.offset
    }

    #[inline]
    #[must_use]
    pub fn size(&self) -> BufferAddress {
        self.size
    }

    pub fn map_async(
        &self,
        mode: MapMode,
        callback: impl FnOnce(Result<(), BufferAsyncError>) + crate::types::WasmNotSend + 'static,
    ) {
        let range = self.offset..self.offset.saturating_add(self.size);
        let invalid = !self.buffer.inner.valid.load(Ordering::Acquire)
            || self.buffer.inner.destroyed.load(Ordering::Acquire)
            || self.buffer.inner.device.hub.is_destroyed_or_lost()
            || range.end > self.buffer.inner.size;
        if invalid {
            self.buffer
                .inner
                .device
                .enqueue_callback(PendingCallback::Map(Box::new(move || {
                    callback(Err(BufferAsyncError));
                })));
            return;
        }
        let expected_gen = {
            let mut st = self
                .buffer
                .inner
                .map_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if *st != MapState::Unmapped {
                drop(st);
                self.buffer
                    .inner
                    .device
                    .enqueue_callback(PendingCallback::Map(Box::new(move || {
                        callback(Err(BufferAsyncError));
                    })));
                return;
            }
            let generation = self.buffer.inner.map_gen.fetch_add(1, Ordering::AcqRel) + 1;
            *st = MapState::Pending {
                generation,
                mode,
                range: range.clone(),
            };
            generation
        };
        let inner = Arc::clone(&self.buffer.inner);
        self.buffer
            .inner
            .device
            .enqueue_callback(PendingCallback::Map(Box::new(move || {
                let ok = {
                    let mut st = inner.map_state.lock().unwrap_or_else(|e| e.into_inner());
                    if matches!(&*st, MapState::Pending { generation, .. } if *generation == expected_gen)
                        && inner.map_gen.load(Ordering::Acquire) == expected_gen
                        && !inner.destroyed.load(Ordering::Acquire)
                        && !inner.device.hub.is_lost()
                    {
                        *st = MapState::Mapped { generation: expected_gen, mode, range };
                        true
                    } else {
                        false
                    }
                };
                callback(if ok { Ok(()) } else { Err(BufferAsyncError) });
            })));
    }

    pub fn get_mapped_range(&self) -> Result<NoopBufferView, MapRangeError> {
        let end = self
            .offset
            .checked_add(self.size)
            .ok_or_else(|| MapRangeError("buffer range overflow".into()))?;
        let st = self
            .buffer
            .inner
            .map_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match &*st {
            MapState::Mapped { range, .. } if self.offset >= range.start && end <= range.end => {}
            _ => return Err(MapRangeError("buffer is not mapped for requested range".into())),
        }
        drop(st);
        let data = self.buffer.inner.data.lock().unwrap_or_else(|e| e.into_inner());
        let start = usize::try_from(self.offset).map_err(|_| MapRangeError("offset overflow".into()))?;
        let finish = usize::try_from(end).map_err(|_| MapRangeError("end overflow".into()))?;
        let slice = data
            .get(start..finish)
            .ok_or_else(|| MapRangeError("mapped range out of bounds".into()))?;
        Ok(NoopBufferView {
            bytes: slice.to_vec(),
        })
    }

    pub fn get_mapped_range_mut(&self) -> Result<NoopBufferViewMut, MapRangeError> {
        let end = self
            .offset
            .checked_add(self.size)
            .ok_or_else(|| MapRangeError("buffer range overflow".into()))?;
        let st = self
            .buffer
            .inner
            .map_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match &*st {
            MapState::Mapped {
                mode: MapMode::Write,
                range,
                ..
            } if self.offset >= range.start && end <= range.end => {}
            _ => {
                return Err(MapRangeError(
                    "buffer is not write-mapped for requested range".into(),
                ));
            }
        }
        drop(st);
        let data = self.buffer.inner.data.lock().unwrap_or_else(|e| e.into_inner());
        let start = usize::try_from(self.offset).map_err(|_| MapRangeError("offset overflow".into()))?;
        let finish = usize::try_from(end).map_err(|_| MapRangeError("end overflow".into()))?;
        let slice = data
            .get(start..finish)
            .ok_or_else(|| MapRangeError("mapped range out of bounds".into()))?;
        Ok(NoopBufferViewMut {
            buffer: Arc::clone(&self.buffer.inner),
            offset: start,
            bytes: slice.to_vec(),
        })
    }
}

/// Immutable mapped view into a [`NoopBuffer`].
#[derive(Debug)]
pub struct NoopBufferView {
    bytes: Vec<u8>,
}

impl Deref for NoopBufferView {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        &self.bytes
    }
}

/// Mutable mapped view into a [`NoopBuffer`]; commits modified bytes back on drop.
pub struct NoopBufferViewMut {
    buffer: Arc<BufferInner>,
    offset: usize,
    bytes: Vec<u8>,
}

impl NoopBufferViewMut {
    #[inline]
    pub fn slice<I: core::slice::SliceIndex<[u8], Output = [u8]>>(
        &mut self,
        bounds: I,
    ) -> crate::types::WriteOnly<'_, [u8]> {
        crate::types::WriteOnly::new(&mut self.bytes[bounds])
    }
}

impl fmt::Debug for NoopBufferViewMut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NoopBufferViewMut")
            .field("offset", &self.offset)
            .field("len", &self.bytes.len())
            .finish()
    }
}

impl Deref for NoopBufferViewMut {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        &self.bytes
    }
}

impl DerefMut for NoopBufferViewMut {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.bytes
    }
}

impl Drop for NoopBufferViewMut {
    fn drop(&mut self) {
        if self.buffer.destroyed.load(Ordering::Acquire) {
            return;
        }
        let mut guard = self.buffer.data.lock().unwrap_or_else(|e| e.into_inner());
        let end = self.offset.saturating_add(self.bytes.len());
        if end <= guard.len() {
            guard[self.offset..end].copy_from_slice(&self.bytes);
        }
    }
}

/// Staging write view returned by `NoopQueue::write_buffer_with`, committing into the target
/// [`NoopBuffer`] on drop.
pub struct NoopQueueWriteBufferView<'a> {
    buffer: &'a NoopBuffer,
    offset: BufferAddress,
    bytes: Vec<u8>,
}

impl<'a> NoopQueueWriteBufferView<'a> {
    pub(crate) fn new(buffer: &'a NoopBuffer, offset: BufferAddress, size: usize) -> Self {
        Self {
            buffer,
            offset,
            bytes: vec![0u8; size],
        }
    }
}

impl Deref for NoopQueueWriteBufferView<'_> {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        &self.bytes
    }
}

impl DerefMut for NoopQueueWriteBufferView<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.bytes
    }
}

impl Drop for NoopQueueWriteBufferView<'_> {
    fn drop(&mut self) {
        self.buffer.write_bytes(self.offset, &self.bytes);
    }
}

struct TextureInner {
    device: Arc<NoopDeviceInner>,
    size: Extent3d,
    mip_level_count: u32,
    sample_count: u32,
    dimension: TextureDimension,
    format: TextureFormat,
    usage: TextureUsages,
    _live: LiveCounter,
}

/// Headless noop texture handle storing full descriptor metadata.
#[derive(Clone)]
pub struct NoopTexture {
    inner: Arc<TextureInner>,
}

impl PartialEq for NoopTexture {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}
impl Eq for NoopTexture {}

impl fmt::Debug for NoopTexture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NoopTexture")
            .field("size", &self.inner.size)
            .field("format", &self.inner.format)
            .finish()
    }
}

impl NoopTexture {
    pub(crate) fn new(
        device: &Arc<NoopDeviceInner>,
        desc: &TextureDescriptor<crate::types::Label<'_>, &[TextureFormat]>,
    ) -> Self {
        Self {
            inner: Arc::new(TextureInner {
                device: Arc::clone(device),
                size: desc.size,
                mip_level_count: desc.mip_level_count.max(1),
                sample_count: desc.sample_count.max(1),
                dimension: desc.dimension,
                format: desc.format,
                usage: desc.usage,
                _live: LiveCounter::new(&device.counters.textures),
            }),
        }
    }

    #[inline] #[must_use] pub fn size(&self) -> Extent3d { self.inner.size }
    #[inline] #[must_use] pub fn width(&self) -> u32 { self.inner.size.width }
    #[inline] #[must_use] pub fn height(&self) -> u32 { self.inner.size.height }
    #[inline] #[must_use] pub fn depth_or_array_layers(&self) -> u32 { self.inner.size.depth_or_array_layers }
    #[inline] #[must_use] pub fn mip_level_count(&self) -> u32 { self.inner.mip_level_count }
    #[inline] #[must_use] pub fn sample_count(&self) -> u32 { self.inner.sample_count }
    #[inline] #[must_use] pub fn dimension(&self) -> TextureDimension { self.inner.dimension }
    #[inline] #[must_use] pub fn format(&self) -> TextureFormat { self.inner.format }
    #[inline] #[must_use] pub fn usage(&self) -> TextureUsages { self.inner.usage }

    #[must_use]
    pub fn as_image_copy(&self) -> TexelCopyTextureInfo<&Self> {
        TexelCopyTextureInfo {
            texture: self,
            mip_level: 0,
            origin: Origin3d::ZERO,
            aspect: TextureAspect::All,
        }
    }

    #[must_use]
    pub fn create_view(&self, desc: &TextureViewDescriptor<crate::types::Label<'_>>) -> NoopTextureView {
        let format = desc.format.unwrap_or(self.inner.format);
        let dimension = desc.dimension.unwrap_or(match self.inner.dimension {
            TextureDimension::D1 => TextureViewDimension::D1,
            TextureDimension::D2 if self.inner.size.depth_or_array_layers > 1 => {
                TextureViewDimension::D2Array
            }
            TextureDimension::D2 => TextureViewDimension::D2,
            TextureDimension::D3 => TextureViewDimension::D3,
        });
        NoopTextureView {
            texture: self.clone(),
            _inner: Arc::new(TextureViewInner {
                _format: format,
                _dimension: dimension,
                _live: LiveCounter::new(&self.inner.device.counters.texture_views),
            }),
        }
    }

    pub fn destroy(&self) {}
}

struct TextureViewInner {
    _format: TextureFormat,
    _dimension: TextureViewDimension,
    _live: LiveCounter,
}

#[derive(Clone)]
pub struct NoopTextureView {
    texture: NoopTexture,
    _inner: Arc<TextureViewInner>,
}
impl NoopTextureView {
    #[inline]
    #[must_use]
    pub fn texture(&self) -> &NoopTexture {
        &self.texture
    }
}

impl fmt::Debug for NoopTextureView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("NoopTextureView")
    }
}

#[derive(Clone, Debug)]
pub struct NoopSampler {
    _live: Arc<LiveCounter>,
}
impl NoopSampler {
    pub(crate) fn new(device: &Arc<NoopDeviceInner>) -> Self {
        Self { _live: Arc::new(LiveCounter::new(&device.counters.samplers)) }
    }
}

#[derive(Clone, Debug)]
pub struct NoopBindGroupLayout {
    _live: Arc<LiveCounter>,
}
impl NoopBindGroupLayout {
    pub(crate) fn new(device: &Arc<NoopDeviceInner>) -> Self {
        Self { _live: Arc::new(LiveCounter::new(&device.counters.bind_group_layouts)) }
    }
}

#[derive(Clone, Debug)]
pub struct NoopBindGroup {
    _live: Arc<LiveCounter>,
}
impl NoopBindGroup {
    pub(crate) fn new(device: &Arc<NoopDeviceInner>) -> Self {
        Self { _live: Arc::new(LiveCounter::new(&device.counters.bind_groups)) }
    }
}

#[derive(Clone, Debug)]
pub struct NoopPipelineLayout {
    _live: Arc<LiveCounter>,
}
impl NoopPipelineLayout {
    pub(crate) fn new(device: &Arc<NoopDeviceInner>) -> Self {
        Self { _live: Arc::new(LiveCounter::new(&device.counters.pipeline_layouts)) }
    }
}

#[derive(Clone, Debug)]
pub struct NoopShaderModule {
    _live: Arc<LiveCounter>,
}
impl PartialEq for NoopShaderModule {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self._live, &other._live)
    }
}
impl Eq for NoopShaderModule {}
impl NoopShaderModule {
    pub(crate) fn new(device: &Arc<NoopDeviceInner>) -> Self {
        Self { _live: Arc::new(LiveCounter::new(&device.counters.shader_modules)) }
    }

    pub fn get_compilation_info(&self) -> core::future::Ready<crate::types::CompilationInfo> {
        core::future::ready(crate::types::CompilationInfo { messages: Vec::new() })
    }
}

#[derive(Clone)]
pub struct NoopRenderPipeline {
    device: Arc<NoopDeviceInner>,
    _live: Arc<LiveCounter>,
}
macro_rules! impl_noop_arc_eq { ($($ty:ident . $field:ident),+ $(,)?) => { $(impl PartialEq for $ty { fn eq(&self, o: &Self) -> bool { Arc::ptr_eq(&self.$field, &o.$field) } } impl Eq for $ty {})+ }; }
impl_noop_arc_eq!(NoopTextureView._inner, NoopSampler._live, NoopBindGroupLayout._live, NoopBindGroup._live, NoopPipelineLayout._live, NoopRenderPipeline._live, NoopComputePipeline._live, NoopQuerySet._live);

impl fmt::Debug for NoopRenderPipeline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("NoopRenderPipeline")
    }
}
impl NoopRenderPipeline {
    pub(crate) fn new(device: &Arc<NoopDeviceInner>) -> Self {
        Self {
            device: Arc::clone(device),
            _live: Arc::new(LiveCounter::new(&device.counters.render_pipelines)),
        }
    }

    #[must_use]
    pub fn get_bind_group_layout(&self, _index: u32) -> NoopBindGroupLayout {
        NoopBindGroupLayout::new(&self.device)
    }
}

#[derive(Clone)]
pub struct NoopComputePipeline {
    device: Arc<NoopDeviceInner>,
    _live: Arc<LiveCounter>,
}
impl fmt::Debug for NoopComputePipeline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("NoopComputePipeline")
    }
}
impl NoopComputePipeline {
    pub(crate) fn new(device: &Arc<NoopDeviceInner>) -> Self {
        Self {
            device: Arc::clone(device),
            _live: Arc::new(LiveCounter::new(&device.counters.compute_pipelines)),
        }
    }

    #[must_use]
    pub fn get_bind_group_layout(&self, _index: u32) -> NoopBindGroupLayout {
        NoopBindGroupLayout::new(&self.device)
    }
}

#[derive(Clone, Debug, Default)]
pub struct NoopPipelineCache;

impl NoopPipelineCache {
    #[must_use]
    pub fn get_data(&self) -> Option<Vec<u8>> {
        None
    }
}

#[derive(Clone, Debug)]
pub struct NoopQuerySet {
    pub(crate) ty: QueryType,
    pub(crate) count: u32,
    _live: Arc<LiveCounter>,
}
impl NoopQuerySet {
    pub(crate) fn new(device: &Arc<NoopDeviceInner>, ty: QueryType, count: u32) -> Self {
        Self {
            ty,
            count,
            _live: Arc::new(LiveCounter::new(&device.counters.query_sets)),
        }
    }

    #[inline] #[must_use] pub const fn query_type(&self) -> QueryType { self.ty }
    #[inline] #[must_use] pub const fn count(&self) -> u32 { self.count }
}

#[derive(Clone, Debug)]
pub struct NoopExternalTexture {
    pub(crate) params: crate::types::ExternalTextureParams,
}
impl NoopExternalTexture {
    pub fn destroy(&self) {}
}
impl NoopExternalTexture {
    pub(crate) fn new(desc: &crate::types::ExternalTextureDescriptor<crate::types::Label<'_>>) -> Self {
        Self {
            params: crate::types::ExternalTextureParams::from_desc(desc),
        }
    }

    #[inline] #[must_use] pub const fn params(&self) -> &crate::types::ExternalTextureParams { &self.params }
}