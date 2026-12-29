//! Dmabufs from another process, read on Rune's Vulkan device.
//!
//! The producer renders frames into dmabufs on the GPU identified by [`device_uuid`] (or
//! [`import_target`]'s render node) using one of the `(fourcc, modifier)` pairs returned by
//! [`import_formats`] (always an **explicit** DRM modifier; [`DRM_FORMAT_MOD_INVALID`] is
//! forbidden under `VK_EXT_image_drm_format_modifier`), and finishes writing a frame before it
//! pushes it (or attaches a `sync_file` [`acquire_fence`](Dmabuf::acquire_fence)).
//!
//! Rune selects the lowest-cost legal Vulkan import path per `(fourcc, modifier)`:
//! - **Direct-sampled zero-copy (single-plane):** RGB/f16 and packed 4:4:4 YCbCr formats
//!   (`ARGB8888`, `ABGR8888`, `XRGB8888`, `XBGR8888`, `ABGR2101010`, `XBGR2101010`,
//!   `ABGR16161616F`, `XBGR16161616F`, `XYUV8888`, `XVYU2101010`) whose explicit modifier supports
//!   linear-filterable `SAMPLED_IMAGE` are wrapped directly in `SHADER_READ_ONLY_OPTIMAL` with
//!   zero per-frame GPU copy (opaque `XRGB`/`XBGR` formats force alpha to `1.0` via `VkImageView`
//!   component swizzle) and cached in a bounded LRU ring keyed by [`DmabufBuffer`] identity.
//! - **Direct-sampled zero-copy (biplanar YCbCr):** `NV12` and `P010` are imported as a single
//!   `VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT | VK_IMAGE_CREATE_EXTENDED_USAGE_BIT` `VkImage` with
//!   `VkImageFormatListCreateInfo` and sampled directly through per-plane `PLANE_0`/`PLANE_1`
//!   views (`R8Unorm`/`Rg8Unorm` for `NV12`, `R16Unorm`/`Rg16Unorm` for `P010`) when the device
//!   enables `samplerYcbcrConversion` and `VkImageFormatListCreateInfo`, both plane view formats
//!   support linear-filterable sampling, and the explicit modifier is importable with those flags
//!   (plus `VK_IMAGE_CREATE_DISJOINT_BIT` when planes use distinct backing fds). Every sampling
//!   submission is bracketed by `FOREIGN`/`EXTERNAL` <-> graphics-queue acquire and release
//!   barriers.
//! - **Copy fallback:** `ARGB2101010`/`XRGB2101010` (10-bit R<->B swizzle), `TRANSFER_SRC`-only
//!   modifiers, `NV12`/`P010` modifiers or drivers that do not support `MUTABLE_FORMAT` per-plane
//!   direct sampling, and frames opting in with [`Dmabuf::prefer_copy`] (when `TRANSFER_SRC` is
//!   importable) copy into a 3-slot pooled texture.
//!
//! When [`on_read`](Dmabuf::on_read) runs depends on the chosen import path:
//! - **Direct-sampled frames** stay retained so Rune can redraw the latest frame without copying
//!   it. `on_read(Ok(()))` fires only after the frame is retired (replaced by a newer push and
//!   released by the renderer or importer, cleared with [`NativeSurface::clear`], or dropped along
//!   with any [`ImportedSurface`]) and every GPU submission sampling it has finished — not
//!   immediately on the first upload or draw. Producers recycling buffers via `on_read` must keep
//!   at least 2–3 buffers (double- or triple-buffered) or avoid blocking the next push on the
//!   active frame's `on_read`, otherwise they stall.
//! - **Copy-fallback frames** fire `on_read(Ok(()))` once the GPU copy submission completes (no
//!   replacement frame is needed), after which the producer may write the buffer again.
//!
//! When a frame cannot be imported (unless another device already owns a live direct-sampled
//! import) or a copy-wait fails, `on_read` gets the error instead. Frames dropped without ever
//! being submitted for sampling or copy are never read, and their `on_read` callback is dropped
//! without running (replacing or clearing a frame on the surface does not guarantee it is never
//! read, because the importer retains pending imports independently of the surface). Wrap the
//! frame in [`GpuFrame`] and use [`GpuFrame::on_release`] (which replaces any existing `on_read`
//! callback rather than supplementing it) if you also need a notification for skipped, cleared,
//! or dropped frames.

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
    DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB2101010, DRM_FORMAT_XRGB8888, DRM_FORMAT_XVYU2101010,
    DRM_FORMAT_XYUV8888,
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
    prefer_copy: bool,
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
            prefer_copy: false,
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

    /// Hints whether Rune should prefer copying this frame into its 3-slot pooled texture instead
    /// of direct-sampling it in place (`false` by default).
    ///
    /// Single-buffer or tight-pool producers can pass `true` so [`on_read`](Self::on_read) fires
    /// once the GPU copy finishes rather than waiting for a replacement frame. This is a hint: if
    /// the frame's explicit modifier is `SAMPLED`-only (no `TRANSFER_SRC` copy is legal for its
    /// backing layout), Rune falls back to direct sampling instead of failing, so the frame stays
    /// retained until retired and GPU sampling completes.
    pub fn prefer_copy(mut self, prefer_copy: bool) -> Self {
        self.prefer_copy = prefer_copy;
        self
    }

    /// Whether [`Self::prefer_copy`] is enabled for this frame.
    pub fn prefers_copy(&self) -> bool {
        self.prefer_copy
    }

    pub(crate) fn is_direct_sampled(&self) -> bool {
        crate::native_surface::lock::lock(&self.state.direct).is_some()
    }

    /// Runs `f` once Rune's GPU has finished reading the frame (`Ok`), or with why it couldn't
    /// (`Err`).
    ///
    /// When `Ok(())` runs depends on the Vulkan import path selected for this frame's
    /// `(fourcc, modifier)` and [`Self::prefer_copy`] (see the [module documentation](self)):
    /// - **Direct-sampled zero-copy** (single-plane RGB/f16 and packed 4:4:4 formats — `ARGB8888`,
    ///   `ABGR8888`, `XRGB8888`, `XBGR8888`, `ABGR2101010`, `XBGR2101010`, `ABGR16161616F`,
    ///   `XBGR16161616F`, `XYUV8888`, `XVYU2101010` — plus biplanar `NV12`/`P010` on devices and
    ///   modifiers supporting `MUTABLE_FORMAT` per-plane linear-filterable `SAMPLED_IMAGE`): Rune
    ///   keeps the dmabuf retained so it can redraw the frame without copying it. `f(Ok(()))` fires
    ///   only once the frame is retired (replaced by a newer push and released by the renderer or
    ///   importer, cleared via [`NativeSurface::clear`], or dropped along with any
    ///   [`ImportedSurface`]) and every GPU submission sampling it has completed — **not**
    ///   immediately on the first upload or draw. Rune drops its cached [`DmabufBuffer`] slot
    ///   lease strictly before calling `f`, so immediate reuse hits an idle slot.
    /// - **Copy fallback** (`ARGB2101010`, `XRGB2101010`, `TRANSFER_SRC`-only modifiers,
    ///   `NV12`/`P010` without `MUTABLE_FORMAT` per-plane direct-sample support, and
    ///   [`Self::prefer_copy`]`(true)` when `TRANSFER_SRC` is importable): `f(Ok(()))` fires once
    ///   the GPU copy into the 3-slot pool completes, without waiting for a later frame.
    ///
    /// Because direct-sampled frames hold their buffer until replaced, producers using `on_read`
    /// for buffer recycling must keep at least 2–3 buffers (double- or triple-buffered: one
    /// displayed, one being written, and optionally a third while a retired frame finishes on
    /// the GPU) or avoid blocking the next push on the active frame's `on_read`. To observe when
    /// a frame finishes drawing without retiring it, use [`NativeSurface::set_observer`] and
    /// inspect [`FrameTiming::completed_at`] (a completed draw alone does not make a
    /// direct-sampled buffer safe to overwrite while it remains retained).
    ///
    /// Import or copy-wait failures deliver `f(Err(reason))` once (unless another device already
    /// owns a live direct-sampled import). Frames dropped without ever being submitted for
    /// sampling or copy drop `f` without running it (replacing or clearing a frame on the surface
    /// does not guarantee it is never read, because the importer retains pending imports
    /// independently of the surface). Wrap the frame in [`GpuFrame`] and attach
    /// [`GpuFrame::on_release`] if you also need notifications for skipped, cleared, or dropped
    /// frames; note that [`GpuFrame::on_release`] replaces an existing [`Dmabuf::on_read`]
    /// callback rather than supplementing it. `f` may run on the thread that drops the retired
    /// frame or on a Rune GPU completion thread, and any panic inside `f` is caught.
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
static DEVICE_UUID: Mutex<Option<[u8; 16]>> = Mutex::new(None);
static TARGET: Mutex<Option<ImportTarget>> = Mutex::new(None);
static FORMATS: Mutex<Vec<(u32, u64)>> = Mutex::new(Vec::new());

/// The Vulkan render GPU recorded by the last window Rune created, when available.
#[doc(hidden)]
pub fn render_gpu_info() -> Option<RenderGpuInfo> {
    crate::native_surface::lock::lock(&RENDER_GPU).clone()
}

/// The Vulkan `deviceUUID` (`VkPhysicalDeviceIDProperties.deviceUUID`) of the GPU the last window
/// Rune made draws on, once it has made one with Vulkan 1.1+: a producer of dmabufs creates its
/// Vulkan device on it so Rune can import frames without a cross-GPU copy. `None` before a window
/// is made, or off Vulkan 1.1+.
pub fn device_uuid() -> Option<[u8; 16]> {
    *crate::native_surface::lock::lock(&DEVICE_UUID)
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

/// Remembers `device`'s GPU, Vulkan UUID, and importable DRM `(fourcc, modifier)` pairs for
/// [`device_uuid`], [`import_target`], [`import_formats`], and [`render_gpu_info`].
pub(crate) fn note_device(device: &rune_gpu::Device) {
    let gpu = vulkan::render_gpu_info(device);
    let uuid = vulkan::device_uuid(device);
    let supported = device.features().contains(rune_gpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF);
    let target = supported.then(|| ImportTarget {
        render_node: gpu.as_ref().and_then(|info| info.render_node.clone()),
    });
    let formats = if supported { import_formats_for_device(device) } else { Vec::new() };
    let old_gpu = std::mem::replace(&mut *crate::native_surface::lock::lock(&RENDER_GPU), gpu);
    *crate::native_surface::lock::lock(&DEVICE_UUID) = uuid;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_surface::dmabuf_barrier::{CacheLookup, DmabufSlotRing};
    use crate::native_surface::pipeline;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    const DIM: u32 = 4;

    fn make_test_dmabuf(fourcc: u32) -> (Arc<DmabufBuffer>, Dmabuf) {
        static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
        let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "rune-dmabuf-direct-release-{}-{seq}.bin",
            std::process::id()
        ));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        let stride = DIM * 4;
        file.set_len(u64::from(stride) * u64::from(DIM)).unwrap();
        std::fs::remove_file(&path).unwrap();
        let plane = DmabufPlane {
            fd: OwnedFd::from(file),
            offset: 0,
            stride,
            modifier: DRM_FORMAT_MOD_LINEAR,
        };
        let buffer = Arc::new(DmabufBuffer::new(plane, [DIM, DIM], fourcc).unwrap());
        let frame = Dmabuf::new(Arc::clone(&buffer));
        (buffer, frame)
    }

    fn attach_direct_sample(
        frame: &Dmabuf,
        device: &rune_gpu::Device,
        texture: &rune_gpu::Texture,
        lease: Option<Arc<()>>,
        sampled: bool,
    ) {
        *crate::native_surface::lock::lock(&frame.state.direct) = Some(DirectSampleState {
            device: device.clone(),
            textures: [texture.clone(), texture.clone()],
            raw_image: rune_gpu::vk::Image::null(),
            aspects: BarrierAspects::Color,
            external_queue_family: ExternalQueueFamily::Foreign,
            queue_family_index: 0,
            lease,
            wait_sem: None,
            sampled,
        });
    }

    #[test]
    fn device_uuid_is_none_before_note_device() {
        assert_eq!(device_uuid(), None);
    }

    #[test]
    fn direct_sample_on_read_fires_on_replace_clear_and_drop_not_while_retained() {
        let Some(gpu) = super::super::gpu_tests::Gpu::headless_wgpu() else {
            return;
        };
        let tex = gpu.device.create_texture(&pipeline::descriptor(
            DIM,
            DIM,
            rune_gpu::TextureFormat::Bgra8Unorm,
        ));
        let mut ring: DmabufSlotRing<DmabufBuffer, u32> = DmabufSlotRing::new(4, 4096);
        let events: Arc<Mutex<Vec<(u64, Result<(), String>)>>> = Arc::new(Mutex::new(Vec::new()));
        let surface = NativeSurface::new();

        // 1. Sampled direct frame does not fire while active or while an extra holder (e.g. a
        //    renderer or in-flight submission) retains it; `on_read(Ok(()))` fires once after
        //    both replacement and the extra holder drop, strictly after its cache lease drops.
        let (buf1, f1) = make_test_dmabuf(DRM_FORMAT_ABGR2101010);
        let lease1 = ring.insert(&buf1, buf1.bytes(), 1).expect("insert buf1");
        let weak_lease1 = Arc::downgrade(&lease1);
        let lease1_count_at_cb = Arc::new(AtomicUsize::new(usize::MAX));
        let lc1 = Arc::clone(&lease1_count_at_cb);
        let ev1 = Arc::clone(&events);
        let f1 = f1.on_read(move |res| {
            lc1.store(weak_lease1.strong_count(), Ordering::SeqCst);
            ev1.lock().unwrap().push((1, res));
        });
        attach_direct_sample(&f1, &gpu.device, &tex, Some(lease1), true);
        surface.push_dmabuf(f1, 1).unwrap();
        assert!(
            events.lock().unwrap().is_empty(),
            "active direct-sampled frame must not fire on_read before replace"
        );
        assert!(matches!(ring.lookup(&buf1), CacheLookup::InUse));

        let retained1 = surface.latest().expect("frame 1 retained");
        let (buf2, f2) = make_test_dmabuf(DRM_FORMAT_ABGR2101010);
        let lease2 = ring.insert(&buf2, buf2.bytes(), 2).expect("insert buf2");
        let ev2 = Arc::clone(&events);
        let f2 = f2.on_read(move |res| ev2.lock().unwrap().push((2, res)));
        attach_direct_sample(&f2, &gpu.device, &tex, Some(lease2), true);
        surface.push_dmabuf(f2, 2).unwrap();
        assert!(
            events.lock().unwrap().is_empty(),
            "on_read must wait until renderer or in-flight holders drop too"
        );

        drop(retained1);
        assert_eq!(lease1_count_at_cb.load(Ordering::SeqCst), 0);
        assert_eq!(*events.lock().unwrap(), vec![(1, Ok(()))]);
        assert!(matches!(
            ring.lookup(&buf1),
            CacheLookup::Hit { value: 1, .. }
        ));

        // 2. Direct replacement with no external holder releases the previous sampled frame, and
        //    `clear` releases the next one.
        let (_, f3) = make_test_dmabuf(DRM_FORMAT_ARGB8888);
        let ev3 = Arc::clone(&events);
        let f3 = f3.on_read(move |res| ev3.lock().unwrap().push((3, res)));
        attach_direct_sample(&f3, &gpu.device, &tex, None, true);
        surface.push_dmabuf(f3, 3).unwrap();
        assert_eq!(*events.lock().unwrap(), vec![(1, Ok(())), (2, Ok(()))]);

        surface.clear();
        assert_eq!(
            *events.lock().unwrap(),
            vec![(1, Ok(())), (2, Ok(())), (3, Ok(()))]
        );

        // 3. Dropping `NativeSurface` releases an active sampled direct frame.
        let (_, f4) = make_test_dmabuf(DRM_FORMAT_ARGB8888);
        let ev4 = Arc::clone(&events);
        let f4 = f4.on_read(move |res| ev4.lock().unwrap().push((4, res)));
        attach_direct_sample(&f4, &gpu.device, &tex, None, true);
        surface.push_dmabuf(f4, 4).unwrap();
        assert_eq!(events.lock().unwrap().len(), 3);
        drop(surface);
        assert_eq!(
            *events.lock().unwrap(),
            vec![(1, Ok(())), (2, Ok(())), (3, Ok(())), (4, Ok(()))]
        );

        // 4. Unsampled direct frame (prepared, never submitted) drops its lease without calling
        //    `on_read`, while `GpuFrame::on_release` still fires on retirement.
        let surface = NativeSurface::new();
        let (buf5, f5) = make_test_dmabuf(DRM_FORMAT_ARGB8888);
        let lease5 = ring.insert(&buf5, buf5.bytes(), 5).expect("insert buf5");
        let weak_lease5 = Arc::downgrade(&lease5);
        let ev5 = Arc::clone(&events);
        let f5 = f5.on_read(move |res| ev5.lock().unwrap().push((5, res)));
        attach_direct_sample(&f5, &gpu.device, &tex, Some(lease5), false);
        surface.push_dmabuf(f5, 5).unwrap();
        surface.clear();
        assert_eq!(weak_lease5.strong_count(), 0);
        assert_eq!(events.lock().unwrap().len(), 4);

        let released = Arc::new(AtomicUsize::new(0));
        let rel_sampled = Arc::clone(&released);
        let (_, f6) = make_test_dmabuf(DRM_FORMAT_ABGR2101010);
        attach_direct_sample(&f6, &gpu.device, &tex, None, true);
        surface
            .push_gpu_frame(
                GpuFrame::from_dmabuf(f6).on_release(move || {
                    rel_sampled.fetch_add(1, Ordering::SeqCst);
                }),
                6,
            )
            .unwrap();
        assert_eq!(released.load(Ordering::SeqCst), 0);

        let rel_unsampled = Arc::clone(&released);
        let (_, f7) = make_test_dmabuf(DRM_FORMAT_ABGR2101010);
        attach_direct_sample(&f7, &gpu.device, &tex, None, false);
        surface
            .push_gpu_frame(
                GpuFrame::from_dmabuf(f7).on_release(move || {
                    rel_unsampled.fetch_add(1, Ordering::SeqCst);
                }),
                7,
            )
            .unwrap();
        assert_eq!(released.load(Ordering::SeqCst), 1);
        surface.clear();
        assert_eq!(released.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn dmabuf_prefer_copy_defaults_false_and_toggles() {
        let (_, frame) = make_test_dmabuf(DRM_FORMAT_ARGB8888);
        assert!(!frame.prefers_copy());
        let frame = frame.prefer_copy(true);
        assert!(frame.prefers_copy());
        let frame = frame.prefer_copy(false);
        assert!(!frame.prefers_copy());
    }
}
