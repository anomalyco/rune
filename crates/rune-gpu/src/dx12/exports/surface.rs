//! Concrete zero-vtable `Queue`, `Surface`, `SurfaceTexture`, `CurrentSurfaceTexture`, and `util`
//! helpers for `dx12::exports`.

use core::fmt;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use rune_alloc::SmallBuf;
use rune_win32::Win32::Foundation::{HANDLE, RECT};
use crate::win_com::{DXGI_FRAME_STATISTICS, ID3D12Fence, IDXGISwapChain3};

use crate::types::{
    BufferAddress, BufferSize, CommandEncoderDescriptor, DisplayHdrInfo, Extent3d, SubmissionIndex,
    SurfaceCapabilities, SurfaceConfiguration, SurfaceTarget, TexelCopyBufferLayout,
    TexelCopyTextureInfo, TextureFormat, TextureViewDescriptor,
};

use super::super::{Dx12CommandBuffer, Dx12Error, UploadSlice};
use super::super::device::Dx12Device;
use super::super::swapchain::{Dx12Surface, Dx12SurfaceTexture, SurfaceError, TryPresentError};
use super::super::sync::{Dx12Queue, Dx12SyncState};
use super::command::CommandBuffer;
use super::resources::{self, Buffer, QueueWriteBufferView, Texture, TextureView};
use super::{Adapter, Device};

#[derive(Clone)]
pub struct Queue(pub(crate) Dx12Queue);

impl fmt::Debug for Queue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Dx12ExportQueue")
    }
}

impl Queue {
    pub fn wait_d3d12_fence(&self, fence: &ID3D12Fence, value: u64) -> Result<(), Dx12Error> {
        self.0.wait_d3d12_fence(fence, value)
    }

    pub fn signal_d3d12_fence(&self, fence: &ID3D12Fence, value: u64) -> Result<(), Dx12Error> {
        self.0.signal_d3d12_fence(fence, value)
    }

    #[cold]
    #[inline(never)]
    fn report_error(&self, context: &str, err: &Dx12Error) {
        if err.is_device_lost() {
            mark_sync_device_lost(&self.0.sync, format!("In {context}: {err}"));
        } else {
            resources::report_dx12_error(self.0.error_hub(), err);
        }
    }

    pub fn write_buffer(&self, buffer: &Buffer, offset: BufferAddress, data: &[u8]) {
        let Some(raw) = buffer.raw_dx12() else { return };
        if let Err(err) = self.0.write_buffer(raw, offset, data) {
            self.report_error("Queue::write_buffer", &err);
        }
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
        let raw = buffer.raw_dx12()?;
        if self.0.sync.removed.load(Ordering::Acquire)
            || self.0.sync.error_hub.is_destroyed_or_lost()
        {
            return None;
        }
        match self.0.alloc_buffer_write(raw, offset, bytes) {
            Ok(slice) => Some(QueueWriteBufferView::new(self, buffer, offset, slice)),
            Err(err) => {
                self.report_error("Queue::write_buffer_with", &err);
                None
            }
        }
    }

    pub(super) fn commit_buffer_write(&self, buffer: &Buffer, offset: BufferAddress, slice: UploadSlice) {
        let Some(raw) = buffer.raw_dx12() else {
            self.0.sync.upload_ring.reclaim_unused_slice(slice);
            return;
        };
        if self.0.sync.removed.load(Ordering::Acquire)
            || self.0.sync.error_hub.is_destroyed_or_lost()
        {
            self.0.sync.upload_ring.reclaim_unused_slice(slice);
            return;
        }
        if let Err(err) = self.0.commit_buffer_write(raw, offset, slice) {
            self.report_error("Queue::write_buffer_with", &err);
        }
    }

    pub fn write_texture(
        &self,
        texture: TexelCopyTextureInfo<&Texture>,
        data: &[u8],
        layout: TexelCopyBufferLayout,
        size: Extent3d,
    ) {
        let Some(tex) = texture.texture.raw_dx12() else { return };
        if let Err(err) = self.0.write_texture_aspect(
            tex, texture.mip_level, texture.origin, texture.aspect, data, layout, size,
        ) {
            self.report_error("Queue::write_texture", &err);
        }
    }

    #[inline]
    pub fn submit<I: IntoIterator<Item = CommandBuffer>>(&self, command_buffers: I) -> SubmissionIndex {
        self.submit_batch(command_buffers.into_iter().filter_map(|cb| cb.raw).collect())
    }

    #[inline(never)]
    fn submit_batch(&self, cbs: SmallBuf<Dx12CommandBuffer, 4>) -> SubmissionIndex {
        match self.0.submit(cbs) {
            Ok(index) => index,
            Err(err) => {
                self.report_error("Queue::submit", &err);
                SubmissionIndex::new(0)
            }
        }
    }

    pub fn present(&self, texture: SurfaceTexture) {
        texture.present();
    }

    #[must_use]
    pub fn get_timestamp_period(&self) -> f32 {
        self.0.get_timestamp_period()
    }

    pub fn on_submitted_work_done(&self, callback: impl FnOnce() + Send + 'static) {
        self.0.on_submitted_work_done(callback);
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
    device: Dx12Device,
    raw: Option<Dx12SurfaceTexture>,
}

impl PartialEq for SurfaceTexture { fn eq(&self, o: &Self) -> bool { self.texture == o.texture && self.suboptimal == o.suboptimal } }
impl Eq for SurfaceTexture {}
impl fmt::Debug for SurfaceTexture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dx12ExportSurfaceTexture")
            .field("suboptimal", &self.suboptimal)
            .finish()
    }
}

#[cold]
#[inline(never)]
fn mark_sync_device_lost(sync: &Dx12SyncState, message: String) {
    sync.removed.store(true, Ordering::Release);
    sync.fail_and_run_pending_maps_on_loss();
    sync.error_hub.mark_lost_now(crate::types::DeviceLostReason::Unknown, message);
}

impl SurfaceTexture {
    /// Returns a whole-image 2D [`TextureView`] for this swapchain image and optional format
    /// override (DX12 caches default back-buffer views inside `ConfiguredSwapchain` so no extra
    /// host-side view reference is held across `ResizeBuffers`).
    #[inline]
    #[must_use]
    pub fn cached_view(&self, format: Option<TextureFormat>) -> TextureView {
        self.texture.create_view(&TextureViewDescriptor {
            format: format.filter(|&f| f != self.texture.format()),
            ..Default::default()
        })
    }

    fn report_transition_error(&self, err: &Dx12Error) {
        if err.is_device_lost() {
            mark_sync_device_lost(&self.device.sync, format!("In SurfaceTexture::present: {err}"));
        } else {
            resources::report_dx12_error(&self.device.error_hub, err);
        }
    }

    /// Presents via `IDXGISwapChain1::Present1` directly when the backbuffer is already in
    /// `D3D12_RESOURCE_STATE_PRESENT` with no pending staged uploads; otherwise submits a fallback
    /// `"dx12_present"` transition encoder (flushing any staged uploads) before presenting.
    /// Drops the acquired swapchain texture without presenting if transition submission fails
    /// so the waitable frame-latency permit is retained for the next acquire.
    pub fn present(mut self) {
        let Some(st) = self.raw.take() else { return };
        let present_res = match st.try_present_if_ready() {
            Ok(()) => return,
            Err(TryPresentError::Surface(err)) => Err(err),
            Err(TryPresentError::NeedsTransition(st)) => {
                let transition_res = self
                    .device
                    .create_command_encoder(&CommandEncoderDescriptor {
                        label: Some("dx12_present"),
                    })
                    .and_then(|mut enc| {
                        enc.transition_for_present(&st.texture);
                        enc.finish()
                    })
                    .and_then(|cb| {
                        let queue = Dx12Queue { sync: Arc::clone(&self.device.sync) };
                        queue.submit([cb])
                    });
                if let Err(err) = transition_res {
                    st.mark_present_count_untracked();
                    drop(st);
                    self.report_transition_error(&err);
                    return;
                }
                st.present()
            }
        };
        if let Err(err) = present_res {
            if matches!(err, SurfaceError::Lost) {
                mark_sync_device_lost(
                    &self.device.sync,
                    format!("In SurfaceTexture::present: {err}"),
                );
            } else {
                self.device
                    .error_hub
                    .report_internal(format!("In SurfaceTexture::present: {err}"));
            }
        }
    }
}

/// Concrete DX12 presentation surface retaining any owned window target until AFTER
/// `Dx12Surface` (and its `IDXGISwapChain3`) is destroyed.
pub struct Surface<'window> {
    pub(crate) raw: Dx12Surface,
    bound: Mutex<Option<Dx12Device>>,
    _target: Option<SurfaceTarget<'window>>,
}

impl Drop for Surface<'_> {
    fn drop(&mut self) {
        self.raw.unconfigure();
    }
}

impl fmt::Debug for Surface<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Dx12ExportSurface")
    }
}

impl<'window> Surface<'window> {
    pub(super) fn new(raw: Dx12Surface, target: Option<SurfaceTarget<'window>>) -> Self {
        Self {
            raw,
            bound: Mutex::new(None),
            _target: target,
        }
    }

    #[must_use]
    pub fn get_capabilities(&self, adapter: &Adapter) -> SurfaceCapabilities {
        self.raw.get_capabilities(&adapter.0)
    }

    #[must_use]
    pub fn get_default_config(
        &self,
        adapter: &Adapter,
        width: u32,
        height: u32,
    ) -> Option<SurfaceConfiguration> {
        self.raw.get_default_config(&adapter.0, width, height)
    }

    #[must_use]
    pub fn display_hdr_info(&self, _adapter: &Adapter) -> DisplayHdrInfo {
        self.raw.display_hdr_info()
    }

    #[must_use]
    pub fn buffer_count(&self) -> Option<u32> {
        self.raw.buffer_count()
    }

    #[must_use]
    pub fn waitable_handle(&self) -> Option<HANDLE> {
        self.raw.waitable_handle()
    }

    #[must_use]
    pub fn swap_chain(&self) -> Option<IDXGISwapChain3> {
        self.raw.swap_chain()
    }

    #[must_use]
    pub fn last_present_count(&self) -> Option<u32> {
        self.raw.last_present_count()
    }

    #[must_use]
    pub fn frame_statistics(&self) -> Option<DXGI_FRAME_STATISTICS> {
        self.raw.frame_statistics()
    }

    pub fn set_present_rects(&self, rects: &[RECT]) {
        self.raw.set_present_rects(rects);
    }

    pub fn set_prefer_flip_discard(&self, prefer: bool) {
        self.raw.set_prefer_flip_discard(prefer);
    }

    #[must_use]
    pub fn take_present_count_untracked(&self) -> bool {
        self.raw.take_present_count_untracked()
    }

    #[must_use]
    pub fn uses_composition_swapchain(&self) -> bool {
        self.raw.uses_composition_swapchain()
    }

    pub fn configure(&self, device: &Device, config: &SurfaceConfiguration) {
        if device.0.error_hub.is_destroyed_or_lost() {
            return;
        }
        let queue = Dx12Queue { sync: Arc::clone(&device.0.sync) };
        match self.raw.configure(&device.0, &queue, config) {
            Ok(()) => {
                *self.bound.lock().unwrap_or_else(|e| e.into_inner()) = Some(device.0.clone());
            }
            Err(SurfaceError::Lost) => {
                mark_sync_device_lost(&device.0.sync, format!("In Surface::configure: {}", SurfaceError::Lost));
            }
            Err(err) => device.0.error_hub.report_validation(format!("In Surface::configure: {err}")),
        }
    }

    #[must_use]
    pub const fn take_present_uncommitted(&self) -> bool { false }

    pub fn unconfigure(&self) {
        self.raw.unconfigure();
        let bound = self.bound.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(bound);
    }

    #[must_use]
    pub fn get_current_texture(&self) -> CurrentSurfaceTexture {
        let bound = self.bound.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(device) = bound else {
            return CurrentSurfaceTexture::Validation;
        };
        match self.raw.get_current_texture() {
            Ok(st) => {
                let Some(tex) = Texture::try_valid(
                    st.texture.clone(),
                    &device.heaps,
                    &device.error_hub,
                    &device.counters,
                    false,
                ) else {
                    // A concurrent `configure` switched devices between reading `self.bound` and
                    // acquiring `st`; release `st` (returning its acquire permit) without caching
                    // `device`'s metadata on another device's backbuffer.
                    drop(st);
                    return CurrentSurfaceTexture::Outdated;
                };
                CurrentSurfaceTexture::Success(SurfaceTexture {
                    texture: tex,
                    suboptimal: false,
                    device,
                    raw: Some(st),
                })
            }
            Err(SurfaceError::Timeout) => CurrentSurfaceTexture::Timeout,
            Err(SurfaceError::Outdated) => CurrentSurfaceTexture::Outdated,
            Err(SurfaceError::Lost | SurfaceError::OutOfMemory) => CurrentSurfaceTexture::Lost,
            Err(SurfaceError::Other(_)) => CurrentSurfaceTexture::Validation,
        }
    }
}

/// Utility compatibility helpers matching `wgpu::util`.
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