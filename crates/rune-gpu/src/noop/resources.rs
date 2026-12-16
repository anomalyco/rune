//! Pure-Rust backing resources (`Vec<u8>` buffers, textures, views, samplers, pipelines, queries)
//! for the headless `noop` GPU backend.

use core::fmt;
use core::ops::{Bound, Deref, DerefMut, Range, RangeBounds};
use core::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::types::{
    BufferAddress, BufferAsyncError, BufferDescriptor, BufferSize, BufferUsages, MapMode,
    MapRangeError, QueryType,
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
        let name = desc.label.unwrap_or("buffer");
        let max = device.limits.max_buffer_size;
        let validation_err = if desc.usage.is_empty() {
            Some(format!("{name}: buffer usage must not be empty"))
        } else if !BufferUsages::all().contains(desc.usage) {
            Some(format!("{name}: buffer usage contains unknown flags"))
        } else if desc.usage.contains(BufferUsages::MAP_READ | BufferUsages::MAP_WRITE) {
            Some(format!("{name}: buffer usage must not combine MAP_READ and MAP_WRITE"))
        } else if desc.size > max {
            Some(format!("{name}: buffer size {} exceeds max_buffer_size ({max})", desc.size))
        } else if desc.mapped_at_creation
            && !desc.size.is_multiple_of(crate::types::COPY_BUFFER_ALIGNMENT)
        {
            Some(format!(
                "{name}: mapped_at_creation buffer size {} must be a multiple of {}",
                desc.size,
                crate::types::COPY_BUFFER_ALIGNMENT,
            ))
        } else {
            None
        };
        let (bytes, valid) = if let Some(msg) = validation_err {
            device.hub.report_validation(msg);
            (Vec::new(), false)
        } else {
            match usize::try_from(desc.size) {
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

    pub(crate) fn is_valid(&self) -> bool {
        self.inner.valid.load(Ordering::Acquire)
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
        {
            let mut st = self.inner.map_state.lock().unwrap_or_else(|e| e.into_inner());
            *st = MapState::Unmapped;
        }
        *self.inner.data.lock().unwrap_or_else(|e| e.into_inner()) = Vec::new();
    }

    #[cfg(test)]
    pub(crate) fn allocated_capacity(&self) -> usize {
        self.inner.data.lock().unwrap_or_else(|e| e.into_inner()).capacity()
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
        if self.inner.destroyed.load(Ordering::Acquire) {
            return;
        }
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
        if self.inner.destroyed.load(Ordering::Acquire) {
            return;
        }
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
        let at = self.buffer.inner.device.current_submission();
        self.map_async_at(at, mode, callback);
    }

    pub(crate) fn map_async_at(
        &self,
        at: u64,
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
                .enqueue_callback_at(at, PendingCallback::Map(Box::new(move || {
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
                    .enqueue_callback_at(at, PendingCallback::Map(Box::new(move || {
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
            .enqueue_callback_at(at, PendingCallback::Map(Box::new(move || {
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
        let generation = match &*st {
            MapState::Mapped {
                generation,
                mode: MapMode::Write,
                range,
            } if self.offset >= range.start && end <= range.end => *generation,
            _ => {
                return Err(MapRangeError(
                    "buffer is not write-mapped for requested range".into(),
                ));
            }
        };
        drop(st);
        let data = self.buffer.inner.data.lock().unwrap_or_else(|e| e.into_inner());
        let start = usize::try_from(self.offset).map_err(|_| MapRangeError("offset overflow".into()))?;
        let finish = usize::try_from(end).map_err(|_| MapRangeError("end overflow".into()))?;
        let slice = data
            .get(start..finish)
            .ok_or_else(|| MapRangeError("mapped range out of bounds".into()))?;
        Ok(NoopBufferViewMut {
            buffer: Arc::clone(&self.buffer.inner),
            generation,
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

/// Mutable mapped view into a [`NoopBuffer`]; commits modified bytes back on drop while the
/// originating write mapping remains active.
pub struct NoopBufferViewMut {
    buffer: Arc<BufferInner>,
    generation: u64,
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
        // Hold `map_state` before `data` to keep lock ordering strict and prevent a concurrent
        // `unmap()` or `destroy()` from invalidating the mapping mid-commit.
        let st = self.buffer.map_state.lock().unwrap_or_else(|e| e.into_inner());
        if self.buffer.destroyed.load(Ordering::Acquire)
            || self.buffer.map_gen.load(Ordering::Acquire) != self.generation
        {
            return;
        }
        let Some(end) = self.offset.checked_add(self.bytes.len()) else {
            return;
        };
        let (Ok(start_u64), Ok(end_u64)) = (u64::try_from(self.offset), u64::try_from(end)) else {
            return;
        };
        let active = matches!(
            &*st,
            MapState::Mapped {
                generation,
                mode: MapMode::Write,
                range,
            } if *generation == self.generation && start_u64 >= range.start && end_u64 <= range.end
        );
        if !active {
            return;
        }
        let mut guard = self.buffer.data.lock().unwrap_or_else(|e| e.into_inner());
        if !self.buffer.destroyed.load(Ordering::Acquire)
            && self.buffer.map_gen.load(Ordering::Acquire) == self.generation
            && end <= guard.len()
        {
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

pub use super::texture::{NoopTexture, NoopTextureView};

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
impl_noop_arc_eq!(NoopSampler._live, NoopBindGroupLayout._live, NoopBindGroup._live, NoopPipelineLayout._live, NoopRenderPipeline._live, NoopComputePipeline._live, NoopQuerySet._live);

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