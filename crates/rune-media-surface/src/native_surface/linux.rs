//! Dmabufs from another process, read on Rune's Vulkan device.
//!
//! The producer renders frames into dmabufs on the GPU at [`import_target`]'s render node using
//! one of the `(fourcc, modifier)` pairs returned by [`import_formats`] (always an **explicit**
//! DRM modifier; [`DRM_FORMAT_MOD_INVALID`] is forbidden under
//! `VK_EXT_image_drm_format_modifier`), and finishes writing a frame before it pushes it (or
//! attaches a `sync_file` [`acquire_fence`](Dmabuf::acquire_fence)).
//!
//! Rune selects the lowest-cost legal Vulkan import path per `(fourcc, modifier)`:
//! - **Direct-sampled zero-copy:** single-plane RGB/f16 formats (`ARGB8888`, `ABGR8888`,
//!   `XRGB8888`, `XBGR8888`, `ABGR2101010`, `XBGR2101010`, `ABGR16161616F`, `XBGR16161616F`) whose
//!   explicit modifier supports linear-filterable `SAMPLED_IMAGE` are wrapped directly as
//!   `rune_gpu::TextureUses::RESOURCE` (`SHADER_READ_ONLY_OPTIMAL`) with zero per-frame GPU copy
//!   (opaque `XRGB`/`XBGR` formats force alpha to `1.0` via `VkImageView` component swizzle) and
//!   cached in a bounded LRU ring keyed by [`DmabufBuffer`] identity. Every sampling submission is
//!   bracketed by `FOREIGN`/`EXTERNAL` <-> graphics-queue acquire and release barriers.
//! - **Copy fallback:** biplanar YCbCr (`NV12`, `P010`), `ARGB2101010`/`XRGB2101010` (10-bit R<->B
//!   swizzle), and `TRANSFER_SRC`-only modifiers copy into a 3-slot pooled texture.
//!
//! Once Rune's GPU has finished reading the frame (and, for direct-sampled frames, once the frame
//! is no longer retained by the surface), [`on_read`](Dmabuf::on_read) runs with `Ok`, and the
//! producer may write the buffer again. When the frame can't be shown the callback gets the error
//! instead. A frame replaced before it was drawn is never read and its callback is dropped
//! without running: the next frame's covers it.

mod acquire;
mod importer;
mod post;
mod vulkan;

use super::*;
use dmabuf_barrier::{ExternalQueueFamily, ReadTarget, TransferPhase};
use dmabuf_format::{BarrierAspects, DmabufFormatSpec, PlaneMeta};
pub(crate) use importer::Importer;
use pipeline::completion::OnRead;
use std::os::fd::{AsRawFd, OwnedFd};

pub use dmabuf_format::{
    DRM_FORMAT_ABGR16161616F, DRM_FORMAT_ABGR2101010, DRM_FORMAT_ABGR8888,
    DRM_FORMAT_ARGB2101010, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR,
    DRM_FORMAT_NV12, DRM_FORMAT_P010, DRM_FORMAT_XBGR16161616F, DRM_FORMAT_XBGR2101010,
    DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB2101010, DRM_FORMAT_XRGB8888,
};

const _: () = {
    assert!(dmabuf_barrier::VK_QUEUE_FAMILY_EXTERNAL == rune_gpu::vk::QUEUE_FAMILY_EXTERNAL);
    assert!(dmabuf_barrier::VK_QUEUE_FAMILY_FOREIGN_EXT == rune_gpu::vk::QUEUE_FAMILY_FOREIGN_EXT);
};

/// Where one memory plane of a dmabuf lies in its file, in bytes.
#[derive(Debug)]
pub struct DmabufPlane {
    pub fd: OwnedFd,
    pub offset: u32,
    pub stride: u32,
    pub modifier: u64,
}

/// One dmabuf a producer writes frames into, imported once and drawn from as often as it's pushed.
#[derive(Debug)]
pub struct DmabufBuffer {
    planes: Vec<DmabufPlane>,
    fd_lens: Vec<u64>,
    size: [u32; 2],
    spec: &'static DmabufFormatSpec,
    modifier: u64,
    same_backing: bool,
    estimated_bytes: u64,
}

impl DmabufBuffer {
    /// A single-plane `size` (`[width, height]`) buffer of DRM format `fourcc` with an explicit
    /// modifier (never [`DRM_FORMAT_MOD_INVALID`]). For multi-plane modifiers (e.g. Intel CCS,
    /// AMD DCC, or biplanar `NV12`/`P010`), use [`Self::from_planes`].
    pub fn new(plane: DmabufPlane, size: [u32; 2], fourcc: u32) -> Result<Self, String> {
        Self::from_planes(vec![plane], size, fourcc)
    }

    /// A `1..=4` plane `size` (`[width, height]`) buffer of DRM format `fourcc`. All planes must
    /// share one explicit DRM modifier (never [`DRM_FORMAT_MOD_INVALID`]); the plane count is
    /// verified against the device's `drmFormatModifierPlaneCount` at import time.
    #[allow(unsafe_code)]
    pub fn from_planes(planes: Vec<DmabufPlane>, size: [u32; 2], fourcc: u32) -> Result<Self, String> {
        let mut metas = Vec::with_capacity(planes.len());
        let mut fd_lens = Vec::with_capacity(planes.len());
        for plane in &planes {
            let raw_fd = plane.fd.as_raw_fd();
            // SAFETY: `lseek` queries the size of a live descriptor owned by `plane.fd`.
            let len = unsafe { libc::lseek(raw_fd, 0, libc::SEEK_END) };
            // SAFETY: rewinds the same owned descriptor back to offset 0.
            let _ = unsafe { libc::lseek(raw_fd, 0, libc::SEEK_SET) };
            let mut stat = std::mem::MaybeUninit::<libc::stat>::zeroed();
            // SAFETY: `fstat` writes into `stat` for a live descriptor owned by `plane.fd`.
            let dev_ino = if unsafe { libc::fstat(raw_fd, stat.as_mut_ptr()) } == 0 {
                // SAFETY: `fstat` succeeded and initialized `stat`.
                let st = unsafe { stat.assume_init() };
                Some((st.st_dev, st.st_ino))
            } else {
                None
            };
            metas.push(PlaneMeta {
                offset: plane.offset,
                stride: plane.stride,
                modifier: plane.modifier,
                fd_len: len,
                dev_ino,
            });
            fd_lens.push(u64::try_from(len).unwrap_or(0));
        }
        let validated = dmabuf_format::validate_buffer_planes(&metas, size, fourcc)?;
        Ok(Self {
            planes,
            fd_lens,
            size,
            spec: validated.spec,
            modifier: validated.modifier,
            same_backing: validated.same_backing,
            estimated_bytes: validated.estimated_bytes,
        })
    }

    /// The buffer's DRM fourcc code.
    pub fn fourcc(&self) -> u32 {
        self.spec.fourcc
    }

    /// The buffer's explicit DRM format modifier.
    pub fn modifier(&self) -> u64 {
        self.modifier
    }

    /// The buffer's `[width, height]` in pixels.
    pub fn size(&self) -> [u32; 2] {
        self.size
    }

    /// The number of memory planes supplied for this buffer (`1..=4`).
    pub fn plane_count(&self) -> usize {
        self.planes.len()
    }

    fn bytes(&self) -> u64 {
        self.estimated_bytes
    }
}

/// Whether the producer has heard about its frame.
enum Release {
    Unasked,
    Waiting(OnRead),
    Told,
}

type CopyEntry = (rune_gpu::Device, [rune_gpu::Texture; 2], Option<Arc<()>>);

/// Live direct-sampled Vulkan dmabuf binding attached to a [`DmabufState`].
///
/// Dropped before `on_read` fires so the cached `DmabufSlotRing` lease releases first and any
/// unsubmitted binary `wait_sem` is destroyed cleanly.
struct DirectSampleState {
    device: rune_gpu::Device,
    textures: [rune_gpu::Texture; 2],
    raw_image: rune_gpu::vk::Image,
    aspects: BarrierAspects,
    external_queue_family: ExternalQueueFamily,
    queue_family_index: u32,
    lease: Option<Arc<()>>,
    wait_sem: Option<rune_gpu::vk::Semaphore>,
    sampled: bool,
}

impl Drop for DirectSampleState {
    fn drop(&mut self) {
        if let Some(sem) = self.wait_sem.take() {
            acquire::destroy_semaphores(&self.device, vec![sem]);
        }
    }
}

struct DmabufState {
    copies: Mutex<Vec<CopyEntry>>,
    direct: Mutex<Option<DirectSampleState>>,
    release: Mutex<Release>,
}

impl DmabufState {
    fn tell(&self) -> Option<OnRead> {
        match std::mem::replace(&mut *crate::native_surface::lock::lock(&self.release), Release::Told) {
            Release::Waiting(f) => Some(f),
            Release::Unasked | Release::Told => None,
        }
    }

    fn told(&self) -> bool {
        matches!(*crate::native_surface::lock::lock(&self.release), Release::Told)
    }
}

impl Drop for DmabufState {
    fn drop(&mut self) {
        // Strict release ordering:
        // 1. Drop `direct` first (releasing direct-sampled textures, cache slot lease, and any
        //    unsubmitted wait semaphore) so the producer's immediate reuse hits an idle slot.
        // 2. Drop `copies` next (releasing any pooled copy slots).
        // 3. Strictly after leases are released, notify `on_read(Ok(()))` once iff a direct-sample
        //    submission actually read this frame. Never-drawn frames drop `Release::Waiting`
        //    without running `on_read` (while letting `GpuFrame::on_release` fire on drop).
        let direct = self.direct.get_mut().unwrap_or_else(|e| e.into_inner()).take();
        let was_sampled = direct.as_ref().is_some_and(|ds| ds.sampled);
        drop(direct);
        let copies = std::mem::take(self.copies.get_mut().unwrap_or_else(|e| e.into_inner()));
        drop(copies);
        if was_sampled
            && let Some(f) = self.tell()
        {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(Ok(())))).ok();
        }
    }
}

/// A finished frame in a [`DmabufBuffer`].
///
/// ```no_run
/// use std::sync::Arc;
/// use rune_media_surface::native_surface::linux::{DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR, Dmabuf, DmabufBuffer, DmabufPlane};
/// # let fd: std::os::fd::OwnedFd = unimplemented!();
/// let plane = DmabufPlane { fd, offset: 0, stride: 5120, modifier: DRM_FORMAT_MOD_LINEAR };
/// let buffer = Arc::new(DmabufBuffer::new(plane, [1280, 720], DRM_FORMAT_ARGB8888).unwrap());
/// let frame = Dmabuf::new(buffer).on_read(|read| eprintln!("frame 42 read: {read:?}"));
/// rune_media_surface::NativeSurface::new().push_dmabuf(frame, 42).unwrap();
/// ```
pub struct Dmabuf {
    buffer: Arc<DmabufBuffer>,
    state: Arc<DmabufState>,
    acquire: Option<super::fence::SyncFileFence>,
    color: ColorInfo,
    full_range: bool,
    hdr_peak_nits: Option<f32>,
}

impl Dmabuf {
    pub fn new(buffer: Arc<DmabufBuffer>) -> Self {
        let color = ColorInfo { transfer: buffer.spec.default_transfer, ..ColorInfo::default() };
        Self {
            buffer,
            state: Arc::new(DmabufState {
                copies: Mutex::new(Vec::new()),
                direct: Mutex::new(None),
                release: Mutex::new(Release::Unasked),
            }),
            acquire: None,
            color,
            full_range: false,
            hdr_peak_nits: None,
        }
    }

    /// Waits on a Linux `sync_file` fd before sampling or copying this dmabuf (GPU wait when
    /// `VK_KHR_external_semaphore_fd` is enabled; off-UI-thread `poll` fallback otherwise).
    pub fn acquire_fence(mut self, fd: OwnedFd) -> Self {
        self.acquire = Some(super::fence::SyncFileFence::new(fd));
        self
    }

    /// Attaches a [`ProducerFence`], replacing any previously attached fence.
    pub fn with_producer_fence(mut self, fence: ProducerFence) -> Self {
        self.acquire = Some(fence.into_sync_file());
        self
    }

    /// Whether this dmabuf carries a producer acquire fence.
    pub fn has_producer_fence(&self) -> bool {
        self.acquire.is_some()
    }

    /// Overrides the frame's [`ColorInfo`] (matrix, transfer, gamut).
    pub fn with_color(mut self, color: ColorInfo) -> Self {
        self.color = color;
        self
    }

    /// Selects full-range (`true`) vs limited/video-range (`false`, default) quantization for
    /// biplanar YCbCr formats (`NV12`, `P010`). Ignored for RGB formats.
    pub fn with_full_range(mut self, full_range: bool) -> Self {
        self.full_range = full_range;
        self
    }

    /// Attaches an explicit HDR peak luminance in `cd/m²` (nits) for BT.2390 tone mapping of
    /// `Transfer::Pq` / `Transfer::Hlg` frames (sanitized like [`GpuFrame::with_hdr_peak_nits`]).
    pub fn with_hdr_peak_nits(mut self, peak_nits: f32) -> Self {
        self.hdr_peak_nits = Some(hdr::sanitize_peak_nits(peak_nits));
        self
    }

    /// Configured sanitized HDR content peak luminance in `cd/m²` (nits), if set.
    pub fn hdr_peak_nits(&self) -> Option<f32> {
        self.hdr_peak_nits
    }

    /// Runs `f` once Rune's GPU has finished reading the frame (`Ok`), or with why it couldn't
    /// (`Err`).
    pub fn on_read(self, f: impl FnOnce(Result<(), String>) + Send + 'static) -> Self {
        let wrapped: OnRead = Box::new(move |result| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(result))).ok();
        });
        let old = std::mem::replace(
            &mut *crate::native_surface::lock::lock(&self.state.release),
            Release::Waiting(wrapped),
        );
        drop(old);
        self
    }

    pub(crate) fn size(&self) -> [u32; 2] {
        self.buffer.size
    }
    pub(crate) fn format(&self) -> Format {
        self.buffer.spec.surface_format(self.full_range)
    }
    pub(crate) fn color(&self) -> ColorInfo {
        self.color
    }

    fn tell(&self) -> Option<OnRead> {
        self.state.tell()
    }

    fn told(&self) -> bool {
        self.state.told()
    }
}

impl std::fmt::Debug for Dmabuf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Dmabuf").field(&self.buffer).finish()
    }
}

/// Where a producer renders frames Rune can import.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ImportTarget {
    /// The render node of the GPU Rune draws windows on (`/dev/dri/renderD128`), when its driver
    /// says (`VK_EXT_physical_device_drm`).
    pub render_node: Option<String>,
}

/// PCI vendor ID and optional DRM render node of the Vulkan physical device Rune draws windows on.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderGpuInfo {
    pub vendor_id: u32,
    pub render_node: Option<String>,
}

static RENDER_GPU: Mutex<Option<RenderGpuInfo>> = Mutex::new(None);
static TARGET: Mutex<Option<ImportTarget>> = Mutex::new(None);
static FORMATS: Mutex<Vec<(u32, u64)>> = Mutex::new(Vec::new());

/// The Vulkan render GPU recorded by the last window Rune created, when available.
#[doc(hidden)]
pub fn render_gpu_info() -> Option<RenderGpuInfo> {
    crate::native_surface::lock::lock(&RENDER_GPU).clone()
}

/// The GPU the last window Rune made draws on, once one has been made with a Vulkan device that
/// imports dmabufs (`VK_EXT_external_memory_dma_buf` and `VK_EXT_image_drm_format_modifier`);
/// `None` before, or when it can't.
pub fn import_target() -> Option<ImportTarget> {
    crate::native_surface::lock::lock(&TARGET).clone()
}

/// Explicit `(fourcc, modifier)` pairs the last window's Vulkan device can import via
/// `VK_EXT_image_drm_format_modifier`. Empty before a window device is noted or when dmabuf import
/// is unavailable; never contains [`DRM_FORMAT_MOD_INVALID`].
pub fn import_formats() -> Vec<(u32, u64)> {
    crate::native_surface::lock::lock(&FORMATS).clone()
}

/// Queries explicit `(fourcc, modifier)` pairs `device` can import via
/// `VK_EXT_image_drm_format_modifier`. Never contains [`DRM_FORMAT_MOD_INVALID`].
pub fn import_formats_for_device(device: &rune_gpu::Device) -> Vec<(u32, u64)> {
    vulkan::query_device_modifiers(device).pairs(device.features())
}

/// Remembers `device`'s GPU and importable DRM `(fourcc, modifier)` pairs for [`import_target`],
/// [`import_formats`], and [`render_gpu_info`].
pub(crate) fn note_device(device: &rune_gpu::Device) {
    let gpu = vulkan::render_gpu_info(device);
    let supported = device.features().contains(rune_gpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF);
    let target = supported.then(|| ImportTarget {
        render_node: gpu.as_ref().and_then(|info| info.render_node.clone()),
    });
    let formats = if supported { import_formats_for_device(device) } else { Vec::new() };
    let old_gpu = std::mem::replace(&mut *crate::native_surface::lock::lock(&RENDER_GPU), gpu);
    let old_target = std::mem::replace(&mut *crate::native_surface::lock::lock(&TARGET), target);
    let old_formats = std::mem::replace(&mut *crate::native_surface::lock::lock(&FORMATS), formats);
    drop((old_gpu, old_target, old_formats));
}

/// `frame`'s picture on `device`, through the importer in `slot`. Tells the producer about every
/// failure (unless another device already owns a live direct-sampled import). When `batch` is
/// true, copy-fallback frames accumulate in one encoder until `Importer::flush_batch`.
pub(crate) fn import(
    slot: &mut Option<Importer>,
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    surface: usize,
    frame: &Dmabuf,
    max_texture_dimension_2d: u32,
    batch: bool,
) -> Result<fence::ImportStep<([rune_gpu::Texture; 2], bool)>, String> {
    let result = if frame.size().iter().any(|v| *v > max_texture_dimension_2d) {
        Err("video dimensions exceed this GPU device's texture limit".into())
    } else {
        match slot {
            Some(importer) => Ok(importer),
            empty => Importer::new(device).map(|importer| empty.insert(importer)),
        }
        .and_then(|importer| importer.import(queue, surface, frame, batch))
    };
    if let Err(e) = &result {
        let no_direct = crate::native_surface::lock::lock(&frame.state.direct).is_none();
        if no_direct && let Some(f) = frame.tell() {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(Err(e.clone())))).ok();
        }
    }
    result
}

/// Acquire/release barrier command buffers bracketing a `SurfaceRenderer::submit` or
/// `SurfaceImporter::submit` that samples one or more direct-imported Linux dmabufs.
pub(crate) struct DirectBarriers {
    acquire: Option<rune_gpu::CommandBuffer>,
    release: Option<rune_gpu::CommandBuffer>,
}

/// Stages any pending `sync_file` wait semaphores on `queue` and records matching
/// `FOREIGN/EXTERNAL <-> graphics_qfi` acquire and release barriers for all direct-sampled
/// Linux dmabuf frames in `dmabufs`.
pub(crate) fn prepare_direct_submit<'a>(
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    dmabufs: impl IntoIterator<Item = &'a Dmabuf>,
) -> (Option<DirectBarriers>, Option<acquire::WaitSemGuard>) {
    let mut raw_images: Vec<(rune_gpu::vk::Image, BarrierAspects)> = Vec::new();
    let mut wait_sems: Vec<rune_gpu::vk::Semaphore> = Vec::new();
    let mut barrier_params: Option<(ExternalQueueFamily, u32)> = None;

    for dmabuf in dmabufs {
        let mut guard = crate::native_surface::lock::lock(&dmabuf.state.direct);
        let Some(ds) = guard.as_mut() else {
            continue;
        };
        if ds.device != *device {
            continue;
        }
        ds.sampled = true;
        barrier_params.get_or_insert((ds.external_queue_family, ds.queue_family_index));
        raw_images.push((ds.raw_image, ds.aspects));
        if let Some(sem) = ds.wait_sem.take() {
            wait_sems.push(sem);
        }
    }
    let Some((external, qfi)) = barrier_params else {
        return (None, None);
    };
    let mut unique_images = Vec::with_capacity(raw_images.len());
    dmabuf_barrier::dedup_handles_into(&raw_images, &mut unique_images);
    let acquire = vulkan::encode_barrier_cb(
        device,
        TransferPhase::Acquire,
        ReadTarget::DirectSample,
        external,
        qfi,
        &unique_images,
    );
    let release = vulkan::encode_barrier_cb(
        device,
        TransferPhase::Release,
        ReadTarget::DirectSample,
        external,
        qfi,
        &unique_images,
    );
    acquire::stage_wait_semaphores(queue, &wait_sems);
    let sem_guard =
        (!wait_sems.is_empty()).then(|| acquire::WaitSemGuard::new(device.clone(), wait_sems));
    (Some(DirectBarriers { acquire, release }), sem_guard)
}

/// Submits `encoder` on `queue`, bracketing it with `barriers` when direct-sampled Linux dmabufs
/// were sampled by `encoder`.
pub(crate) fn submit_with_barriers(
    queue: &rune_gpu::Queue,
    encoder: rune_gpu::CommandEncoder,
    barriers: Option<DirectBarriers>,
) -> rune_gpu::SubmissionIndex {
    match barriers {
        Some(DirectBarriers { acquire, release }) => {
            let mut cbs = Vec::with_capacity(3);
            if let Some(acq) = acquire {
                cbs.push(acq);
            }
            cbs.push(encoder.finish());
            if let Some(rel) = release {
                cbs.push(rel);
            }
            queue.submit(cbs)
        }
        None => queue.submit([encoder.finish()]),
    }
}
