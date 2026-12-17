//! Weak, device-loss-aware handle to a Rune host's GPU device and queue for off-frame workers.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

#[cfg(doc)]
use super::{Compositor, Frame};
use super::DeviceKey;

/// What a [`GpuHandle`] lends: a Rune GPU's device and queue. The GPU holds the only strong
/// reference, so no handle keeps a device alive after Rune lets it go.
#[doc(hidden)] pub struct Lease {
    device: rune_gpu::Device,
    queue: rune_gpu::Queue,
    /// D3D12 removes a device before wgpu hears of it, as `Gpu::is_lost` knows.
    removal: rune_gpu::health::Removal,
}

impl Lease {
    #[doc(hidden)] pub fn new(device: &rune_gpu::Device, queue: &rune_gpu::Queue) -> Arc<Lease> {
        Arc::new(Lease { device: device.clone(), queue: queue.clone(), removal: rune_gpu::health::Removal::watch(device) })
    }
}

/// Rune's device and queue for work off the frame: worker threads upload buffers and atlases and
/// build pipelines ahead of the compositor that draws with them. `Clone`, and `Send + Sync` off
/// the web; take one from [`Frame::gpu_handle`] whenever [`Frame::device_key`] changes, or, on
/// macOS, before the first frame from [`prewarm_gpu_with`](crate::prewarm_gpu_with).
///
/// - **Borrow, don't keep.** [`GpuHandle::with`] lends the device and queue for one closure. Keep
///   what it makes (buffers, textures, pipelines), not clones of the device or queue.
/// - **Loss.** [`GpuHandle::is_lost`] turns true, and `with` returns `None`, once the device is
///   lost (a driver reset, a failed Metal command buffer, `Device::destroy`) or Rune has let it go
///   (replaced after a loss, its window closed, `GpuLossPolicy::Terminal`). Drop what you made on
///   it then, as [`Compositor::release_gpu`] drops the compositor's: everything made on a device
///   keeps it alive, and on D3D12 a removed device blocks its replacement until it's gone. The
///   compositor's next frame has a new key and a new handle to build on.
/// - **Matching frames.** What a handle made draws in frames whose `device_key` is its
///   [`GpuHandle::key`].
/// - **Pipelines.** Build them on a worker too, while Rune draws the first frames. Pass a
///   `wgpu::PipelineCache` when `device.features()` has `PIPELINE_CACHE` (device-dependent on
///   Rune's native Metal backend—check `device.features()` rather than assuming support, as
///   devices without `MTLBinaryArchive` / `architecture` omit it; wgpu's Metal backend doesn't
///   expose it): save its `get_data` and pass it back on the next launch, and pipelines it holds
///   are made without compiling. Stale data (another GPU, OS or Rune build) just compiles again.
/// - **Ordering.** `Queue::write_buffer` and `write_texture` calls land ahead of the queue's next
///   submission, so a resource handed to the compositor after `with` returns has its bytes in the
///   frame that draws it. Command buffers a worker submits run in submission order with Rune's
///   frames; wait for them off the frame with `Queue::on_submitted_work_done` and `Device::poll`.
///
/// ```no_run
/// # use rune::compose::{Compositor, DeviceKey, Frame, GpuHandle};
/// # use rune::wgpu;
/// # use std::sync::mpsc::Sender;
/// struct Pages { key: Option<DeviceKey>, worker: Sender<GpuHandle> }
///
/// impl Compositor<()> for Pages {
///     fn render(&mut self, f: &mut Frame<'_, ()>) {
///         if self.key != Some(f.device_key()) && let Some(gpu) = f.gpu_handle() {
///             self.key = Some(gpu.key());
///             self.worker.send(gpu).ok(); // the worker builds on this device from now on
///         }
///         f.draw_ui();
///     }
/// }
///
/// // On the worker thread:
/// fn upload(gpu: &GpuHandle, bytes: &[u8]) -> Option<wgpu::Buffer> {
///     gpu.with(|device, queue| {
///         let buffer = device.create_buffer(&wgpu::BufferDescriptor {
///             label: Some("scene"), size: bytes.len() as u64,
///             usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false,
///         });
///         queue.write_buffer(&buffer, 0, bytes);
///         buffer
///     })
/// }
/// ```
#[derive(Clone)]
pub struct GpuHandle {
    lease: Weak<Lease>,
    lost: Arc<AtomicBool>,
    key: DeviceKey,
}

impl GpuHandle {
    #[doc(hidden)] pub fn new(lease: Weak<Lease>, lost: Arc<AtomicBool>, key: DeviceKey) -> GpuHandle {
        GpuHandle { lease, lost, key }
    }

    /// The [`Frame::device_key`] of the frames this device draws.
    pub fn key(&self) -> DeviceKey {
        self.key
    }

    /// Whether the device was lost or Rune let it go: drop what was made on it.
    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire) || self.lease.upgrade().is_none_or(|lease| lease.removal.removed())
    }

    /// Runs `f` with the device and queue, or returns `None` once [`GpuHandle::is_lost`]. The
    /// device stays alive while `f` runs, even if Rune lets it go meanwhile, so keep `f` short.
    #[inline(never)]
    fn upgrade_live(&self) -> Option<Arc<Lease>> {
        if self.lost.load(Ordering::Acquire) { return None }
        self.lease.upgrade().filter(|lease| !lease.removal.removed())
    }

    pub fn with<R>(&self, f: impl FnOnce(&rune_gpu::Device, &rune_gpu::Queue) -> R) -> Option<R> {
        let lease = self.upgrade_live()?;
        Some(f(&lease.device, &lease.queue))
    }
}

impl std::fmt::Debug for GpuHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GpuHandle").field("key", &self.key).field("lost", &self.is_lost()).finish()
    }
}
