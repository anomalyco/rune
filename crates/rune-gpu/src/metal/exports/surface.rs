//! Zero-vtable `Queue`, `Surface`, `SurfaceTexture`, `CurrentSurfaceTexture`, and `util`
//! helpers for `metal::exports`.

#![allow(unsafe_code)]

use core::fmt;
use core::sync::atomic::Ordering;
use std::sync::Arc;

use rune_alloc::SmallBuf;
use rune_objc::AnyObject;

use crate::types::{
    BufferAddress, BufferAsyncError, BufferSize, DisplayHdrInfo, ErrorFilter, Extent3d,
    SubmissionIndex, SurfaceCapabilities, SurfaceConfiguration, SurfaceTarget,
    TexelCopyBufferLayout, TexelCopyTextureInfo, TextureFormat, TextureViewDescriptor,
};

use super::super::queue::MetalQueue;
use super::super::resource::{BufferRaw, MappedRange};
use super::super::submit::Callback;
use super::super::surface::{MetalOutput, MetalSurface};
use super::super::upload_ring::RING_MAX_SLICE;
use super::super::write_check::{BufferSide, check_write_buffer};
use super::command::CommandBuffer;
use super::resources::{Buffer, MetalMapState, QueueWriteBufferView, Texture, TextureView};
use super::{Adapter, Device};

/// Stack-inline capacity for multi-CB submit batches and deferred callback lists.
pub(crate) const INLINE_SUBMIT_BATCH: usize = 4;

const MAPPED_SUBMIT_ERR: &str =
    "Queue::submit: command buffer references a mapped or pending-map buffer";

pub(in super::super) enum WriteCommitError {
    Destroyed,
    Mapped,
}

pub(in super::super) struct WriteCommitGuard<'a>(&'a MetalMapState);

impl Drop for WriteCommitGuard<'_> {
    fn drop(&mut self) {
        let mut tracker = self.0.lock();
        tracker.pending_commits = tracker.pending_commits.saturating_sub(1);
    }
}

pub(in super::super) fn begin_write_commit(
    buffer: &Buffer,
) -> Result<Option<WriteCommitGuard<'_>>, WriteCommitError> {
    let Some(map_tracker) = &buffer.map_tracker else {
        return if buffer.raw.store.is_destroyed() {
            Err(WriteCommitError::Destroyed)
        } else {
            Ok(None)
        };
    };
    let mut tracker = map_tracker.lock();
    if tracker.destroyed || buffer.raw.store.is_destroyed() {
        return Err(WriteCommitError::Destroyed);
    }
    if tracker.is_mapped_or_pending() {
        return Err(WriteCommitError::Mapped);
    }
    tracker.pending_commits = tracker.pending_commits.saturating_add(1);
    Ok(Some(WriteCommitGuard(map_tracker)))
}

#[derive(Clone)]
pub struct Queue(pub(super) Arc<MetalQueue>);

impl fmt::Debug for Queue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MetalExportQueue")
    }
}

impl Queue {
    pub fn write_buffer(&self, buffer: &Buffer, offset: BufferAddress, data: &[u8]) {
        let shared = &self.0.0;
        if shared.is_lost() || shared.error_hub.is_destroyed_or_lost() {
            return;
        }
        if !Arc::ptr_eq(shared, &buffer.raw.shared) {
            shared.report(
                ErrorFilter::Validation,
                "Queue::write_buffer: buffer does not belong to this queue's device".into(),
            );
            return;
        }
        if !buffer.raw.store.is_valid() {
            return;
        }
        let _commit_guard = match begin_write_commit(buffer) {
            Ok(guard) => guard,
            Err(WriteCommitError::Destroyed) => {
                shared.report(
                    ErrorFilter::Validation,
                    "Queue::write_buffer: cannot write to a destroyed buffer".into(),
                );
                return;
            }
            Err(WriteCommitError::Mapped) => {
                shared.report(
                    ErrorFilter::Validation,
                    "Queue::write_buffer: cannot write to a mapped or pending-map buffer".into(),
                );
                return;
            }
        };
        self.0.write_buffer_direct(&buffer.raw, offset, data);
    }

    #[must_use]
    pub fn write_buffer_with<'a>(
        &'a self,
        buffer: &'a Buffer,
        offset: BufferAddress,
        size: BufferSize,
    ) -> Option<QueueWriteBufferView<'a>> {
        let bytes = size.get();
        if usize::try_from(bytes).ok().is_none_or(|n| n > isize::MAX as usize)
            || offset.checked_add(bytes).is_none_or(|end| end > buffer.size())
        {
            return None;
        }
        let store = &buffer.raw.store;
        if !store.is_valid() || store.is_destroyed() {
            return None;
        }
        let shared = &self.0.0;
        if shared.is_lost() || shared.error_hub.is_destroyed_or_lost() {
            return None;
        }
        if !Arc::ptr_eq(shared, &buffer.raw.shared) {
            shared.report(
                ErrorFilter::Validation,
                "Queue::write_buffer_with: buffer does not belong to this queue's device".into(),
            );
            return None;
        }
        let mapped = match &buffer.map_tracker {
            Some(map_tracker) => {
                let tracker = map_tracker.lock();
                if tracker.destroyed {
                    return None;
                }
                tracker.is_mapped_or_pending()
            }
            None => false,
        };
        if mapped {
            shared.report(
                ErrorFilter::Validation,
                "Queue::write_buffer_with: cannot write to a mapped or pending-map buffer".into(),
            );
            return None;
        }
        if let Err(err) = check_write_buffer(
            BufferSide { size: store.size(), usage: buffer.raw.usage },
            offset,
            bytes,
        ) {
            shared.report(
                ErrorFilter::Validation,
                format!(
                    "Queue::write_buffer_with: invalid write ({err:?}), which wgpu reports as a validation error"
                ),
            );
            return None;
        }
        // Keep standalone allocations for full-buffer zero-copy swaps (`Store::try_replace_full`)
        // and slices above `RING_MAX_SLICE`; suballocate partial/pinned writes from the ring.
        let full_replaceable = offset == 0 && bytes == store.size() && !store.pinned();
        let staged = if !full_replaceable && bytes <= RING_MAX_SLICE {
            shared.trim.upload_ring.lease_range(shared, bytes, crate::types::COPY_BUFFER_ALIGNMENT)
        } else {
            BufferRaw::new(shared, bytes, Some("rune metal write_buffer_with"))
                .map(|raw| (Arc::new(raw).range(0..bytes), 0usize))
        };
        let Some((range, zero_len)) = staged else {
            shared.report(
                ErrorFilter::OutOfMemory,
                format!(
                    "Queue::write_buffer_with: Metal could not allocate {bytes}-byte staging buffer"
                ),
            );
            return None;
        };
        let mut view = QueueWriteBufferView::new(self, buffer, offset, range);
        if zero_len > 0 && let Some(stale) = view.get_mut(..zero_len) {
            stale.fill(0);
        }
        Some(view)
    }

    pub(super) fn commit_write_buffer_view(
        &self,
        buffer: &Buffer,
        offset: BufferAddress,
        staging: MappedRange,
    ) {
        let MappedRange::Live { at, len, _raw: staging } = staging else {
            return;
        };
        let shared = &self.0.0;
        let mut ring_lease = shared.trim.upload_ring.take_view_lease(&staging, at.as_ptr().addr(), len);
        if shared.is_lost() || shared.error_hub.is_destroyed_or_lost() {
            return;
        }
        let _commit_guard = match begin_write_commit(buffer) {
            Ok(guard) => guard,
            Err(WriteCommitError::Destroyed) => return,
            Err(WriteCommitError::Mapped) => {
                drop(ring_lease);
                drop(staging);
                shared.report(
                    ErrorFilter::Validation,
                    "Queue::write_buffer_with: cannot write to a mapped or pending-map buffer".into(),
                );
                return;
            }
        };
        let store = &buffer.raw.store;
        if !store.is_valid() || store.is_destroyed() {
            return;
        }
        let staging = if ring_lease.is_none()
            && offset == 0
            && len as u64 == store.size()
            && !store.pinned()
        {
            match store.try_replace_full(shared, staging, || {
                shared.recording.load(Ordering::Acquire) == 0
            }) {
                Ok(()) => return,
                Err(staging) => staging,
            }
        } else {
            staging
        };
        if store.is_destroyed() {
            return;
        }
        {
            // SAFETY: `at..at + len` (`len <= isize::MAX`) is an in-bounds, not-yet-submitted
            // range of shared Metal buffer storage, exclusively owned either as a standalone
            // `BufferRaw` or as the disjoint upload-ring slice pinned by `ring_lease`.
            let data = unsafe { core::slice::from_raw_parts(at.as_ptr(), len) };
            let wrote = if store.pinned() {
                store.write_idle(shared, offset, data)
            } else {
                store.write_ahead(shared, offset, data, || {
                    shared.recording.load(Ordering::Acquire) == 0
                })
            };
            if wrote {
                return;
            }
        }
        if store.is_destroyed() {
            return;
        }
        let Some(target) = store.gpu_write() else {
            return;
        };
        let src_offset = ring_lease.as_ref().map_or(0, |lease| lease.offset() as usize);
        shared.upload(
            "write_buffer",
            |blit| {
                // SAFETY: both ranges are in bounds, checked by `check_write_buffer` on creation
                // and `MetalUploadRing::lease_range` for suballocated slices.
                unsafe {
                    blit.copy_from_buffer_to_buffer(
                        &staging.raw,
                        src_offset,
                        &target.raw,
                        offset as usize,
                        len,
                    )
                }
                if let Some(lease) = ring_lease.as_mut() {
                    shared.trim.upload_ring.mark_encoded(lease.slab_id());
                    lease.mark_committed();
                }
            },
            [staging.clone() as _, target.clone() as _],
            None,
        );
    }

    pub fn write_texture(
        &self,
        texture: TexelCopyTextureInfo<&Texture>,
        data: &[u8],
        layout: TexelCopyBufferLayout,
        size: Extent3d,
    ) {
        self.0.write_texture_direct(
            texture.texture.raw.raw.clone(),
            texture.aspect,
            texture.mip_level,
            texture.origin,
            data,
            layout,
            size,
        );
    }

    #[inline]
    pub fn submit<I: IntoIterator<Item = CommandBuffer>>(&self, command_buffers: I) -> SubmissionIndex {
        let mut iter = command_buffers.into_iter();
        let Some(first) = iter.next() else {
            return SubmissionIndex::new(0);
        };
        let Some(second) = iter.next() else {
            drop(iter);
            return self.submit_one(first);
        };
        let mut batch: SmallBuf<CommandBuffer, INLINE_SUBMIT_BATCH> =
            SmallBuf::with_capacity(iter.size_hint().0.saturating_add(2));
        batch.push(first);
        batch.push(second);
        batch.extend(iter);
        self.submit_batch(batch)
    }

    #[inline(never)]
    fn submit_one(&self, mut first: CommandBuffer) -> SubmissionIndex {
        if first.used_buffers.iter().any(|m| m.is_mapped_or_pending()) {
            // Drop `work_done` (rejected batch never executed) and fail deferred maps BEFORE
            // `report()`, because an uncaptured validation error panics.
            first.work_done.clear();
            let deferred_maps = core::mem::take(&mut first.deferred_maps);
            drop(first);
            for (_, _, _, map_cb) in deferred_maps {
                map_cb(Err(BufferAsyncError));
            }
            self.0.0.report(ErrorFilter::Validation, MAPPED_SUBMIT_ERR.into());
            return SubmissionIndex::new(0);
        }
        let raw = first.raw.take().expect("CommandBuffer not dropped");
        let deferred_maps = core::mem::take(&mut first.deferred_maps);
        let work_done = core::mem::take(&mut first.work_done);
        let last = self.0.submit_direct_no_drain(raw);
        drop(first);
        for (buf, mode, range, map_cb) in deferred_maps {
            buf.slice(range).map_async(mode, map_cb);
        }
        for done in work_done {
            self.0.0.after(Callback::Done(done));
        }
        self.0.drain_callbacks();
        last
    }

    #[inline(never)]
    fn submit_batch(&self, batch: SmallBuf<CommandBuffer, INLINE_SUBMIT_BATCH>) -> SubmissionIndex {
        if batch
            .iter()
            .any(|cb| cb.used_buffers.iter().any(|m| m.is_mapped_or_pending()))
        {
            // Drop `work_done` (rejected batch never executed) and fail all deferred maps BEFORE
            // `report()`, because an uncaptured validation error panics.
            for mut cb in batch {
                cb.work_done.clear();
                let deferred_maps = core::mem::take(&mut cb.deferred_maps);
                drop(cb);
                for (_, _, _, map_cb) in deferred_maps {
                    map_cb(Err(BufferAsyncError));
                }
            }
            self.0.0.report(ErrorFilter::Validation, MAPPED_SUBMIT_ERR.into());
            return SubmissionIndex::new(0);
        }

        let mut last = SubmissionIndex::new(0);
        let mut deferred_maps: SmallBuf<_, INLINE_SUBMIT_BATCH> = SmallBuf::new();
        let mut work_done: SmallBuf<_, INLINE_SUBMIT_BATCH> = SmallBuf::new();
        for mut cb in batch {
            let raw = cb.raw.take().expect("CommandBuffer not dropped");
            last = self.0.submit_direct_no_drain(raw);
            deferred_maps.extend(core::mem::take(&mut cb.deferred_maps));
            work_done.extend(core::mem::take(&mut cb.work_done));
        }
        // Schedule deferred maps strictly before `work_done` after every CB commits, then drain
        // once so no callback can re-enter mid-batch and map callbacks finish ahead of `work_done`.
        for (buf, mode, range, map_cb) in deferred_maps {
            buf.slice(range).map_async(mode, map_cb);
        }
        for done in work_done {
            self.0.0.after(Callback::Done(done));
        }
        self.0.drain_callbacks();
        last
    }

    pub fn present(&self, texture: SurfaceTexture) {
        texture.present();
    }

    #[must_use]
    pub fn get_timestamp_period(&self) -> f32 {
        self.0.0.timestamp_period
    }

    pub fn on_submitted_work_done(&self, callback: impl FnOnce() + Send + 'static) {
        self.0.0.after(Callback::Done(Box::new(callback)));
    }
}

#[derive(Debug)]
pub enum CurrentSurfaceTexture {
    Success(SurfaceTexture),
    Suboptimal(SurfaceTexture),
    Timeout,
    Occluded,
    Outdated,
    Lost,
    Validation,
}

pub struct SurfaceTexture {
    pub texture: Texture,
    pub suboptimal: bool,
    queue: Option<Arc<MetalQueue>>,
    output: Option<MetalOutput>,
}

impl PartialEq for SurfaceTexture { fn eq(&self, o: &Self) -> bool { self.texture == o.texture && self.suboptimal == o.suboptimal } }
impl Eq for SurfaceTexture {}
impl fmt::Debug for SurfaceTexture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MetalExportSurfaceTexture")
            .field("suboptimal", &self.suboptimal)
            .finish()
    }
}

impl SurfaceTexture {
    /// Returns a whole-image 2D [`TextureView`] for this swapchain image and optional format
    /// override (`MetalTexture::create_view` already reuses the backing `MTLTexture` and pools
    /// view handles for matching-format whole-texture views).
    #[inline]
    #[must_use]
    pub fn cached_view(&self, format: Option<TextureFormat>) -> TextureView {
        self.texture.create_view(&TextureViewDescriptor {
            format: format.filter(|&f| f != self.texture.format()),
            ..Default::default()
        })
    }

    /// Direct borrow of the underlying `CAMetalDrawable` (conforming to `MTLDrawable`), if live.
    #[inline]
    #[must_use]
    pub fn drawable(&self) -> Option<&AnyObject> {
        self.output.as_ref()?.drawable.as_deref().map(|d| d.as_any_object())
    }

    /// Presents this drawable via the native Metal queue (`MTLCommandBuffer::presentDrawable:`
    /// or synchronous Core Animation transaction).
    pub fn present(mut self) {
        if let (Some(queue), Some(output)) = (self.queue.take(), self.output.take()) {
            queue.present_direct(&output);
        }
    }
}

/// Concrete Metal presentation surface retaining any owned window target until AFTER
/// `MetalSurface` (and its KVO-synchronized `CAMetalLayer`) is dropped.
pub struct Surface<'window> {
    pub(crate) raw: Arc<MetalSurface>,
    pub(super) bound: Arc<std::sync::Mutex<Option<Arc<MetalQueue>>>>,
    pub(super) _target: Option<SurfaceTarget<'window>>,
}

/// Thread-safe handle leasing `get_current_texture()` and `present()` access to a native Metal
/// surface while its owning `Surface<'window>` retains `_target`.
///
/// Callers must revoke and drop all outstanding leases before reconfiguring, resizing, or
/// dropping the owning `Surface<'window>`.
#[cfg(not(feature = "test-gpu-noop"))]
#[derive(Clone)]
pub struct MetalSurfaceLease {
    raw: Arc<MetalSurface>,
    bound: Arc<std::sync::Mutex<Option<Arc<MetalQueue>>>>,
}

#[cfg(not(feature = "test-gpu-noop"))]
const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<MetalSurfaceLease>();
};

#[cfg(not(feature = "test-gpu-noop"))]
impl fmt::Debug for MetalSurfaceLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MetalSurfaceLease")
    }
}

#[cfg(not(feature = "test-gpu-noop"))]
impl MetalSurfaceLease {
    #[must_use]
    pub fn get_current_texture(&self) -> CurrentSurfaceTexture {
        acquire_current_texture(&self.raw, &self.bound, true)
    }

    pub fn present(&self, texture: SurfaceTexture) {
        texture.present();
    }

    /// Presents `texture` and waits until its Metal command buffer is scheduled before returning.
    /// Returns `true` when the drawable was queued for presentation (not suppressed by hide).
    pub fn present_scheduled(&self, mut texture: SurfaceTexture) -> bool {
        if let (Some(queue), Some(output)) = (texture.queue.take(), texture.output.take()) {
            queue.present_direct_inner(&output, true)
        } else {
            false
        }
    }
}

fn acquire_current_texture(
    raw: &MetalSurface,
    bound: &std::sync::Mutex<Option<Arc<MetalQueue>>>,
    check_occlusion: bool,
) -> CurrentSurfaceTexture {
    let queue = bound.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let (tex, status, output) = raw.get_current_texture_direct(check_occlusion);
    match (tex, status) {
        (Some(t), crate::types::SurfaceStatus::Good) => CurrentSurfaceTexture::Success(SurfaceTexture {
            texture: Texture::new(t),
            suboptimal: false,
            queue,
            output: Some(output),
        }),
        (Some(t), crate::types::SurfaceStatus::Suboptimal) => {
            CurrentSurfaceTexture::Suboptimal(SurfaceTexture {
                texture: Texture::new(t),
                suboptimal: true,
                queue,
                output: Some(output),
            })
        }
        (_, crate::types::SurfaceStatus::Timeout) => CurrentSurfaceTexture::Timeout,
        (_, crate::types::SurfaceStatus::Occluded) => CurrentSurfaceTexture::Occluded,
        (_, crate::types::SurfaceStatus::Outdated) => CurrentSurfaceTexture::Outdated,
        (_, crate::types::SurfaceStatus::Validation) => CurrentSurfaceTexture::Validation,
        (_, crate::types::SurfaceStatus::Lost) | (None, _) => CurrentSurfaceTexture::Lost,
    }
}

impl fmt::Debug for Surface<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MetalExportSurface")
    }
}

impl Surface<'static> {
    /// Creates a concrete Metal surface directly from a non-null `CALayer` / `CAMetalLayer`
    /// pointer without going through `crate::types::SurfaceTargetUnsafe::CoreAnimationLayer`.
    ///
    /// # Safety
    /// `layer` must be a valid non-null `CALayer` / `CAMetalLayer` pointer outliving the surface.
    pub(crate) unsafe fn from_ca_layer(layer: *mut core::ffi::c_void) -> Result<Self, String> {
        let Some(ptr) = core::ptr::NonNull::new(layer) else {
            return Err("null CAMetalLayer pointer".into());
        };
        // SAFETY: caller guarantees `ptr` is a live `CALayer` / `CAMetalLayer`.
        let mtl_layer = unsafe { super::super::surface::from_ca_layer_direct(ptr) };
        Ok(Self {
            raw: Arc::new(super::super::surface::from_layer_direct(mtl_layer)),
            bound: Arc::new(std::sync::Mutex::new(None)),
            _target: None,
        })
    }
}

impl Surface<'_> {
    /// Direct borrow of the underlying `CAMetalLayer` without `as_hal` / `with_layer`.
    #[inline]
    #[must_use]
    pub fn layer(&self) -> &AnyObject {
        self.raw.layer().as_any_object()
    }

    #[must_use]
    pub fn get_capabilities(&self, _adapter: &Adapter) -> SurfaceCapabilities {
        super::super::surface::capabilities_direct()
    }

    #[must_use]
    pub fn get_default_config(
        &self,
        adapter: &Adapter,
        width: u32,
        height: u32,
    ) -> Option<SurfaceConfiguration> {
        let caps = self.get_capabilities(adapter);
        Some(SurfaceConfiguration {
            usage: crate::types::TextureUsages::RENDER_ATTACHMENT,
            format: *caps.formats.first()?,
            color_space: Default::default(),
            width,
            height,
            present_mode: *caps.present_modes.first()?,
            desired_maximum_frame_latency: 2,
            alpha_mode: *caps.alpha_modes.first()?,
            view_formats: Vec::new(),
        })
    }

    #[must_use]
    pub fn display_hdr_info(&self, _adapter: &Adapter) -> DisplayHdrInfo {
        super::super::surface::display_hdr_info_direct(self.raw.layer())
    }

    pub fn configure(&self, device: &Device, config: &SurfaceConfiguration) {
        if device.0.shared.error_hub.is_destroyed_or_lost() {
            return;
        }
        self.raw.configure_direct(&device.0, config);
        *self.bound.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(Arc::new(MetalQueue(device.0.shared.clone())));
    }

    #[must_use]
    pub const fn take_present_uncommitted(&self) -> bool { false }

    /// Creates a cloneable `Send + Sync` lease for off-main-thread drawable acquisition and
    /// presentation while this `Surface<'window>` retains ownership of `_target`.
    #[cfg(not(feature = "test-gpu-noop"))]
    #[must_use]
    pub fn lease(&self) -> MetalSurfaceLease {
        MetalSurfaceLease {
            raw: Arc::clone(&self.raw),
            bound: Arc::clone(&self.bound),
        }
    }

    #[must_use]
    pub fn get_current_texture(&self) -> CurrentSurfaceTexture {
        acquire_current_texture(&self.raw, &self.bound, true)
    }

    #[must_use]
    pub(in crate::metal) fn get_current_texture_ignoring_occlusion(&self) -> CurrentSurfaceTexture {
        acquire_current_texture(&self.raw, &self.bound, false)
    }
}

/// Utility compatibility helpers matching `crate::types::util`.
pub mod util {
    use crate::types::{BufferDescriptor, BufferUsages, Label};

    use super::{Buffer, Device};

    #[derive(Clone, Debug)]
    pub struct BufferInitDescriptor<'a> {
        pub label: Label<'a>,
        pub contents: &'a [u8],
        pub usage: BufferUsages,
    }

    pub trait DeviceExt {
        fn create_buffer_init(&self, descriptor: &BufferInitDescriptor<'_>) -> Buffer;
    }

    impl DeviceExt for Device {
        fn create_buffer_init(&self, descriptor: &BufferInitDescriptor<'_>) -> Buffer {
            let len = descriptor.contents.len() as u64;
            let padded = (len + 3) & !3;
            let buffer = self.create_buffer(&BufferDescriptor {
                label: descriptor.label,
                size: padded,
                usage: descriptor.usage,
                mapped_at_creation: true,
            });
            if padded > 0 {
                if let Ok(mut view) = buffer.slice(..padded).get_mapped_range_mut() {
                    view[..descriptor.contents.len()].copy_from_slice(descriptor.contents);
                    view[descriptor.contents.len()..].fill(0);
                }
            }
            buffer.unmap();
            buffer
        }
    }
}

#[cfg(test)]
#[path = "mapped_submit_tests.rs"]
mod mapped_submit_tests;

#[cfg(test)]
#[path = "write_buffer_tests.rs"]
mod write_buffer_tests;

#[cfg(test)]
mod submit_iter_drop_tests {
    use core::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use crate::metal::exports;
    use crate::types::{
        BufferDescriptor, BufferUsages, CommandEncoderDescriptor, DeviceDescriptor, ErrorFilter,
        InstanceDescriptor, MapMode, RequestAdapterOptions,
    };

    #[test]
    fn submit_drops_iterator_before_rejected_map_callbacks() {
        let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
        let Ok(adapter) = rune_core::task::block_on(
            instance.request_adapter(&RequestAdapterOptions::default()),
        ) else {
            return;
        };
        let Ok((device, queue)) =
            rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
        else {
            return;
        };
        let src = device.create_buffer(&BufferDescriptor {
            label: Some("iter_drop_mapped"),
            size: 16,
            usage: BufferUsages::MAP_WRITE | BufferUsages::COPY_SRC,
            mapped_at_creation: true,
        });
        let dst = device.create_buffer(&BufferDescriptor {
            label: Some("iter_drop_dst"),
            size: 16,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        for count in [1usize, 2] {
            let lock = Arc::new(Mutex::new(0usize));
            let seen_err = Arc::new(AtomicBool::new(false));
            let mut pending = Vec::with_capacity(count);
            for i in 0..count {
                let mut enc =
                    device.create_command_encoder(&CommandEncoderDescriptor::default());
                if i == 0 {
                    enc.copy_buffer_to_buffer(&src, 0, &dst, 0, Some(16));
                    let (lock_cb, err_cb) = (Arc::clone(&lock), Arc::clone(&seen_err));
                    enc.map_buffer_on_submit(&dst, MapMode::Read, .., move |res| {
                        assert!(res.is_err());
                        assert!(
                            lock_cb.try_lock().is_ok(),
                            "iterator guard must be dropped before deferred map callback runs"
                        );
                        err_cb.store(true, Ordering::Release);
                    });
                }
                pending.push(enc.finish());
            }
            let mut guard = lock.lock().unwrap();
            let scope = device.push_error_scope(ErrorFilter::Validation);
            assert_eq!(
                queue
                    .submit(core::iter::from_fn(move || {
                        *guard += 1;
                        pending.pop()
                    }))
                    .index,
                0
            );
            assert!(rune_core::task::block_on(scope.pop()).is_some());
            assert!(seen_err.load(Ordering::Acquire));
        }
        src.unmap();
    }
}