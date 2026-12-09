//! Dmabufs from another process, read on Rune's Vulkan device.
//!
//! The producer renders frames into dmabufs on the GPU at [`import_target`]'s render node using
//! one of the `(fourcc, modifier)` pairs returned by [`import_formats`] (always an **explicit**
//! DRM modifier; [`DRM_FORMAT_MOD_INVALID`] is forbidden under
//! `VK_EXT_image_drm_format_modifier`), and finishes writing a frame before it pushes it. Rune
//! imports each buffer once and copies a pushed frame into an owned texture the first time it
//! draws it, then draws that copy as often as it needs in every window on the same device. Once
//! the GPU has finished the copy, a thread of the importer calls the frame's
//! [`on_read`](Dmabuf::on_read) with `Ok` (no later frame or redraw is needed for that), and the
//! producer may write the buffer again. When the frame can't be shown the callback gets the error
//! instead. A frame replaced before it was drawn is never read and its callback is dropped
//! without running: the next frame's covers it.

mod acquire;
mod post;
mod vulkan;

use super::*;
use dmabuf_barrier::{AccessMask, BarrierSpec, ExternalQueueFamily, ImageLayout, PipelineStage, TransferPhase};
use dmabuf_format::{BarrierAspects, DmabufFormatSpec, PlaneMeta};
use pipeline::completion::{OnRead, ReadWorker};
use post::PostProcess;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::Weak;
use std::time::Duration;
use vulkan::DeviceModifiers;
use wgpu::hal::api::Vulkan;

pub use dmabuf_format::{
    DRM_FORMAT_ABGR16161616F, DRM_FORMAT_ABGR2101010, DRM_FORMAT_ABGR8888,
    DRM_FORMAT_ARGB2101010, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR,
    DRM_FORMAT_NV12, DRM_FORMAT_P010, DRM_FORMAT_XBGR16161616F, DRM_FORMAT_XBGR2101010,
    DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB2101010, DRM_FORMAT_XRGB8888,
};

const _: () = {
    assert!(dmabuf_barrier::VK_QUEUE_FAMILY_EXTERNAL == ash::vk::QUEUE_FAMILY_EXTERNAL);
    assert!(dmabuf_barrier::VK_QUEUE_FAMILY_FOREIGN_EXT == ash::vk::QUEUE_FAMILY_FOREIGN_EXT);
};

fn vk_layout(layout: ImageLayout) -> ash::vk::ImageLayout {
    match layout {
        ImageLayout::General => ash::vk::ImageLayout::GENERAL,
        ImageLayout::TransferSrcOptimal => ash::vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
    }
}

fn vk_stage(stage: PipelineStage) -> ash::vk::PipelineStageFlags {
    match stage {
        PipelineStage::TopOfPipe => ash::vk::PipelineStageFlags::TOP_OF_PIPE,
        PipelineStage::Transfer => ash::vk::PipelineStageFlags::TRANSFER,
        PipelineStage::BottomOfPipe => ash::vk::PipelineStageFlags::BOTTOM_OF_PIPE,
        PipelineStage::AllCommands => ash::vk::PipelineStageFlags::ALL_COMMANDS,
    }
}

fn vk_access(access: AccessMask) -> ash::vk::AccessFlags {
    match access {
        AccessMask::None => ash::vk::AccessFlags::empty(),
        AccessMask::TransferRead => ash::vk::AccessFlags::TRANSFER_READ,
        AccessMask::MemoryWrite => ash::vk::AccessFlags::MEMORY_WRITE,
        AccessMask::MemoryReadWrite => {
            ash::vk::AccessFlags::MEMORY_READ | ash::vk::AccessFlags::MEMORY_WRITE
        }
    }
}

/// How many imported buffers an importer keeps, and how many of their bytes: a producer cycles a
/// few buffers per stream.
const OPENED: usize = 16;
const OPENED_BYTES: u64 = 512 << 20;
/// Owned copy targets kept per active surface: enough to avoid stalling against in-flight
/// swapchain frames while capping VRAM well below `KEPT_BINDS`.
const COPY_SLOTS: usize = 3;
/// How long the importer waits for its copy to finish before it gives the frame up.
const READ_TIMEOUT: Duration = Duration::from_secs(10);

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
            let rewind = unsafe { libc::lseek(raw_fd, 0, libc::SEEK_SET) };
            drop(rewind);
            let mut stat = std::mem::MaybeUninit::<libc::stat>::zeroed();
            // SAFETY: `fstat` writes into `stat` for a live descriptor owned by `plane.fd`.
            let dev_ino = if unsafe { libc::fstat(raw_fd, stat.as_mut_ptr()) } == 0 {
                // SAFETY: `fstat` succeeded and initialized `stat`.
                let st = unsafe { stat.assume_init() };
                Some((st.st_dev as u64, st.st_ino as u64))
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

type CopyEntry = (wgpu::Device, [wgpu::Texture; 2], Option<Arc<()>>);

struct DmabufState {
    release: Mutex<Release>,
    copies: Mutex<Vec<CopyEntry>>,
}

impl DmabufState {
    fn tell(&self) -> Option<OnRead> {
        match std::mem::replace(&mut *crate::lock::lock(&self.release), Release::Told) {
            Release::Waiting(f) => Some(f),
            Release::Unasked | Release::Told => None,
        }
    }

    fn told(&self) -> bool {
        matches!(*crate::lock::lock(&self.release), Release::Told)
    }
}

/// A finished frame in a [`DmabufBuffer`].
///
/// ```no_run
/// use std::sync::Arc;
/// use rune_media::native_surface::linux::{DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR, Dmabuf, DmabufBuffer, DmabufPlane};
/// # let fd: std::os::fd::OwnedFd = unimplemented!();
/// let plane = DmabufPlane { fd, offset: 0, stride: 5120, modifier: DRM_FORMAT_MOD_LINEAR };
/// let buffer = Arc::new(DmabufBuffer::new(plane, [1280, 720], DRM_FORMAT_ARGB8888).unwrap());
/// let frame = Dmabuf::new(buffer).on_read(|read| eprintln!("frame 42 read: {read:?}"));
/// rune_media::NativeSurface::new().push_dmabuf(frame, 42).unwrap();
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
                release: Mutex::new(Release::Unasked),
                copies: Mutex::new(Vec::new()),
            }),
            acquire: None,
            color,
            full_range: false,
            hdr_peak_nits: None,
        }
    }

    /// Waits on a Linux `sync_file` fd before copying this dmabuf (GPU wait when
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
    pub fn hdr_peak_nits(&self) -> Option<f32> { self.hdr_peak_nits }

    /// Runs `f` once Rune's GPU has finished reading the frame (`Ok`), or with why it couldn't
    /// (`Err`). It runs on a thread of Rune's.
    pub fn on_read(self, f: impl FnOnce(Result<(), String>) + Send + 'static) -> Self {
        let wrapped: OnRead = Box::new(move |result| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(result))).ok();
        });
        let old = std::mem::replace(&mut *crate::lock::lock(&self.state.release), Release::Waiting(wrapped));
        drop(old);
        self
    }

    pub(crate) fn size(&self) -> [u32; 2] { self.buffer.size }
    pub(crate) fn format(&self) -> Format { self.buffer.spec.surface_format(self.full_range) }
    pub(crate) fn color(&self) -> ColorInfo { self.color }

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

static TARGET: Mutex<Option<ImportTarget>> = Mutex::new(None);
static FORMATS: Mutex<Vec<(u32, u64)>> = Mutex::new(Vec::new());

/// The GPU the last window Rune made draws on, once one has been made with a Vulkan device that
/// imports dmabufs (`VK_EXT_external_memory_dma_buf` and `VK_EXT_image_drm_format_modifier`);
/// `None` before, or when it can't.
pub fn import_target() -> Option<ImportTarget> {
    crate::lock::lock(&TARGET).clone()
}

/// Explicit `(fourcc, modifier)` pairs the last window's Vulkan device can import via
/// `VK_EXT_image_drm_format_modifier`. Empty before a window device is noted or when dmabuf import
/// is unavailable; never contains [`DRM_FORMAT_MOD_INVALID`].
pub fn import_formats() -> Vec<(u32, u64)> {
    crate::lock::lock(&FORMATS).clone()
}

/// Queries explicit `(fourcc, modifier)` pairs `device` can import via
/// `VK_EXT_image_drm_format_modifier`. Never contains [`DRM_FORMAT_MOD_INVALID`].
pub fn import_formats_for_device(device: &wgpu::Device) -> Vec<(u32, u64)> {
    vulkan::query_device_modifiers(device).pairs(device.features())
}

/// Remembers `device`'s GPU and importable DRM `(fourcc, modifier)` pairs for [`import_target`]
/// and [`import_formats`].
pub(crate) fn note_device(device: &wgpu::Device) {
    let supported = device.features().contains(wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF);
    let target = supported.then(|| ImportTarget { render_node: vulkan::render_node(device) });
    let formats = if supported { import_formats_for_device(device) } else { Vec::new() };
    *crate::lock::lock(&TARGET) = target;
    *crate::lock::lock(&FORMATS) = formats;
}

/// `frame`'s picture on `device`, through the importer in `slot`. Tells the producer about every
/// failure. When `batch` is true, copies accumulate in one encoder until `Importer::flush_batch`.
pub(crate) fn import(
    slot: &mut Option<Importer>,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    surface: usize,
    frame: &Dmabuf,
    max_texture_dimension_2d: u32,
    batch: bool,
) -> Result<fence::ImportStep<([wgpu::Texture; 2], bool)>, String> {
    let result = if frame.size().iter().any(|v| *v > max_texture_dimension_2d) {
        Err("video dimensions exceed this GPU device's texture limit".into())
    } else {
        match slot {
            Some(importer) => Ok(importer),
            empty => Importer::new(device).map(|importer| empty.insert(importer)),
        }
        .and_then(|importer| importer.import(queue, surface, frame, batch))
    };
    if let Err(e) = &result
        && let Some(f) = frame.tell()
    {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(Err(e.clone())))).ok();
    }
    result
}

struct CopySlot {
    textures: [wgpu::Texture; 2],
    in_use: Weak<()>,
}

struct CopyPool {
    surface: usize,
    size: [u32; 2],
    formats: [wgpu::TextureFormat; 2],
    needs_render_target: bool,
    slots: Vec<CopySlot>,
}

struct PendingCopy {
    surface: usize,
    state: Arc<DmabufState>,
    textures: [wgpu::Texture; 2],
    lease: Option<Arc<()>>,
}

pub(crate) struct Importer {
    reads: ReadWorker<(wgpu::SubmissionIndex, OnRead)>,
    device: wgpu::Device,
    queue_family_index: u32,
    external_queue_family: ExternalQueueFamily,
    has_external_semaphore_fd: bool,
    modifiers: DeviceModifiers,
    opened: Vec<(Weak<DmabufBuffer>, wgpu::Texture, BarrierAspects)>,
    copies: Vec<CopyPool>,
    post: PostProcess,
    pending_copy: Option<wgpu::CommandEncoder>,
    pending_sources: Vec<(wgpu::Texture, BarrierAspects)>,
    pending_batch: Vec<PendingCopy>,
    pending_wait_sems: Vec<ash::vk::Semaphore>,
    raw_images: Vec<(ash::vk::Image, BarrierAspects)>,
    unique_images: Vec<(ash::vk::Image, BarrierAspects)>,
    image_barriers: Vec<ash::vk::ImageMemoryBarrier<'static>>,
}

impl Drop for Importer {
    fn drop(&mut self) {
        self.pending_copy = None;
        self.pending_sources.clear();
        self.pending_batch.clear();
        acquire::destroy_semaphores(&self.device, std::mem::take(&mut self.pending_wait_sems));
        self.stop();
    }
}

impl Importer {
    #[allow(unsafe_code)]
    fn new(device: &wgpu::Device) -> Result<Self, String> {
        if !device.features().contains(wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF) {
            return Err("this GPU device doesn't import dmabufs".into());
        }
        let (queue_family_index, external_queue_family, has_external_semaphore_fd) = {
            // SAFETY: only queries immutable Vulkan queue-family and enabled-extension metadata.
            let hal = unsafe { device.as_hal::<Vulkan>() }.ok_or("dmabufs need wgpu's Vulkan backend")?;
            let exts = hal.enabled_device_extensions();
            let has_foreign = exts.contains(&ash::ext::queue_family_foreign::NAME);
            let has_sem_fd = exts.contains(&ash::khr::external_semaphore_fd::NAME);
            (hal.queue_family_index(), ExternalQueueFamily::from_extension_support(has_foreign), has_sem_fd)
        };
        let modifiers = vulkan::query_device_modifiers(device);
        let reads = ReadWorker::spawn_device("rune-dmabuf-read", device.clone(), READ_TIMEOUT)
            .map_err(|e| format!("start the dmabuf read thread: {e}"))?;
        Ok(Self {
            reads,
            device: device.clone(),
            queue_family_index,
            external_queue_family,
            has_external_semaphore_fd,
            modifiers,
            opened: Vec::new(),
            copies: Vec::new(),
            post: PostProcess::default(),
            pending_copy: None,
            pending_sources: Vec::new(),
            pending_batch: Vec::new(),
            pending_wait_sems: Vec::new(),
            raw_images: Vec::new(),
            unique_images: Vec::new(),
            image_barriers: Vec::new(),
        })
    }

    pub(crate) fn stop(&mut self) {
        self.reads.stop();
    }

    #[allow(unsafe_code)]
    fn encode_barrier(&mut self, phase: TransferPhase) -> Option<wgpu::CommandBuffer> {
        use ash::vk;
        if self.unique_images.is_empty() {
            return None;
        }
        let spec = BarrierSpec::plan(phase, self.external_queue_family, self.queue_family_index);
        let make = |image: vk::Image, aspect_mask: vk::ImageAspectFlags| {
            vk::ImageMemoryBarrier::default()
                .src_access_mask(vk_access(spec.src_access))
                .dst_access_mask(vk_access(spec.dst_access))
                .old_layout(vk_layout(spec.old_layout))
                .new_layout(vk_layout(spec.new_layout))
                .src_queue_family_index(spec.src_queue_family)
                .dst_queue_family_index(spec.dst_queue_family)
                .image(image)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask,
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: 1,
                })
        };
        self.image_barriers.clear();
        for &(image, aspects) in &self.unique_images {
            match aspects {
                BarrierAspects::Color => {
                    self.image_barriers.push(make(image, vk::ImageAspectFlags::COLOR));
                }
                BarrierAspects::Biplanar => {
                    self.image_barriers.push(make(image, vk::ImageAspectFlags::PLANE_0));
                    self.image_barriers.push(make(image, vk::ImageAspectFlags::PLANE_1));
                }
            }
        }
        let memory_barrier = spec.memory_barrier.map(|m| {
            vk::MemoryBarrier::default()
                .src_access_mask(vk_access(m.src_access))
                .dst_access_mask(vk_access(m.dst_access))
        });
        let memory_barriers: &[vk::MemoryBarrier<'_>] =
            memory_barrier.as_ref().map_or(&[], std::slice::from_ref);
        let label = match phase {
            TransferPhase::Acquire => "dmabuf acquire barrier",
            TransferPhase::Release => "dmabuf release barrier",
        };
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(label) });
        // SAFETY: borrows the raw Vulkan device only to record `vkCmdPipelineBarrier`.
        let hal_device = unsafe { self.device.as_hal::<Vulkan>() }?;
        let image_barriers = &self.image_barriers;
        let mut recorded = false;
        // SAFETY: `encoder` is fresh and used exclusively via `as_hal_mut`; we neither end nor
        // destroy its `VkCommandBuffer`. Every image in `image_barriers` is a live `VkImage` on
        // `hal_device` with `TRANSFER_SRC` usage, single mip/layer, and spec-valid aspect mask(s).
        unsafe {
            encoder.as_hal_mut::<Vulkan, _, _>(|hal_enc| {
                if let Some(hal_enc) = hal_enc {
                    hal_device.raw_device().cmd_pipeline_barrier(
                        hal_enc.raw_handle(),
                        vk_stage(spec.src_stage),
                        vk_stage(spec.dst_stage),
                        vk::DependencyFlags::empty(),
                        memory_barriers,
                        &[],
                        image_barriers,
                    );
                    recorded = true;
                }
            });
        }
        drop(hal_device);
        recorded.then(|| encoder.finish())
    }

    #[allow(unsafe_code)]
    pub(crate) fn flush_batch(&mut self, queue: &wgpu::Queue) {
        let wait_sems = std::mem::take(&mut self.pending_wait_sems);
        let Some(encoder) = self.pending_copy.take() else {
            acquire::destroy_semaphores(&self.device, wait_sems);
            self.pending_sources.clear();
            self.pending_batch.clear();
            return;
        };
        self.raw_images.clear();
        self.raw_images.extend(self.pending_sources.iter().filter_map(|(tex, aspects)| {
            // SAFETY: reads only the raw `VkImage` handle without mutating or destroying it.
            let hal = unsafe { tex.as_hal::<Vulkan>() }?;
            // SAFETY: `hal` is a live Vulkan texture owned by `self.device`.
            Some((unsafe { hal.raw_handle() }, *aspects))
        }));
        dmabuf_barrier::dedup_handles_into(&self.raw_images, &mut self.unique_images);
        let acquire_cb = self.encode_barrier(TransferPhase::Acquire);
        let copy = encoder.finish();
        let release_cb = self.encode_barrier(TransferPhase::Release);
        acquire::stage_wait_semaphores(queue, &wait_sems);
        let submission = queue.submit([acquire_cb, Some(copy), release_cb].into_iter().flatten());
        self.pending_sources.clear();
        let mut callbacks = Vec::new();
        for item in self.pending_batch.drain(..) {
            crate::lock::lock(&item.state.copies).push((self.device.clone(), item.textures, item.lease));
            if let Some(f) = item.state.tell() { callbacks.push(f); }
        }
        acquire::finish_wait_semaphores(&self.reads, &self.device, READ_TIMEOUT, submission, wait_sems, callbacks);
    }

    fn import(&mut self, queue: &wgpu::Queue, surface: usize, frame: &Dmabuf, batch: bool) -> Result<fence::ImportStep<([wgpu::Texture; 2], bool)>, String> {
        if let Some((_, copy, lease)) = crate::lock::lock(&frame.state.copies).iter().find(|(d, _, _)| *d == self.device) {
            let reusable = lease.is_some() && self.copies.iter().any(|p| p.surface == surface && p.slots.iter().any(|s| s.textures == *copy));
            return Ok(fence::ImportStep::Ready((copy.clone(), reusable)));
        }
        if let Some(pending) = self.pending_batch.iter().find(|p| Arc::ptr_eq(&p.state, &frame.state)) {
            let reusable = pending.lease.is_some() && pending.surface == surface;
            return Ok(fence::ImportStep::Ready((pending.textures.clone(), reusable)));
        }
        if frame.told() {
            return Err("the producer may be writing this dmabuf again; another GPU device read it first".into());
        }
        let mut wait_sem = None;
        if let Some(acq) = &frame.acquire {
            let ready = acq.poll_ready()?;
            match fence::resolve_wait_strategy(true, ready, acq.wait_mode(), self.has_external_semaphore_fd) {
                fence::WaitStrategy::ReadyNow => {}
                fence::WaitStrategy::DeferOffThread => return Ok(fence::ImportStep::Deferred(acquire::make_wait_step(acq.dup_fd()?))),
                fence::WaitStrategy::GpuWait => wait_sem = Some(acquire::import_sync_file_semaphore(&self.device, acq.dup_fd()?)?),
            }
        }
        let (textures, lease) = match self.encode_copy(surface, &frame.buffer) {
            Ok(ok) => ok,
            Err(e) => {
                if let Some(sem) = wait_sem { acquire::destroy_semaphores(&self.device, vec![sem]); }
                return Err(e);
            }
        };
        if let Some(sem) = wait_sem { self.pending_wait_sems.push(sem); }
        let reusable = lease.is_some();
        self.pending_batch.push(PendingCopy { surface, state: frame.state.clone(), textures: textures.clone(), lease });
        if !batch { self.flush_batch(queue); }
        Ok(fence::ImportStep::Ready((textures, reusable)))
    }

    pub(crate) fn forget_gone(&mut self, mut is_live_dmabuf: impl FnMut(usize) -> bool) -> bool {
        let before = self.opened.len() + self.copies.len();
        self.opened.retain(|(live, _, _)| live.strong_count() > 0);
        self.copies.retain(|p| is_live_dmabuf(p.surface));
        self.opened.len() + self.copies.len() < before
    }

    fn acquire_copy(
        &mut self,
        surface: usize,
        size: [u32; 2],
        spec: &DmabufFormatSpec,
    ) -> ([wgpu::Texture; 2], Option<Arc<()>>) {
        let formats = spec.copy_formats;
        let needs_render_target = spec.needs_render_target();
        let i = match self.copies.iter().position(|p| p.surface == surface) {
            Some(i) => i,
            None => {
                self.copies.push(CopyPool {
                    surface,
                    size,
                    formats,
                    needs_render_target,
                    slots: Vec::new(),
                });
                self.copies.len() - 1
            }
        };
        let pool = &mut self.copies[i];
        if pool.size != size
            || pool.formats != formats
            || (needs_render_target && !pool.needs_render_target)
        {
            pool.size = size;
            pool.formats = formats;
            pool.needs_render_target = needs_render_target;
            pool.slots.clear();
        }
        if let Some(idx) = pool.slots.iter().position(|s| s.in_use.strong_count() == 0) {
            let mut slot = pool.slots.remove(idx);
            let lease = Arc::new(());
            slot.in_use = Arc::downgrade(&lease);
            let textures = slot.textures.clone();
            pool.slots.push(slot);
            return (textures, Some(lease));
        }
        let extra = if needs_render_target {
            wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::RENDER_ATTACHMENT
        } else {
            wgpu::TextureUsages::COPY_DST
        };
        let mut d0 = pipeline::descriptor(size[0], size[1], formats[0]);
        d0.usage |= extra;
        let t0 = self.device.create_texture(&d0);
        let textures = if spec.logical_planes == 2 {
            let [cw, ch] = spec.plane_copy_extent(size, 1);
            let mut d1 = pipeline::descriptor(cw, ch, formats[1]);
            d1.usage |= wgpu::TextureUsages::COPY_DST;
            [t0, self.device.create_texture(&d1)]
        } else {
            [t0.clone(), t0]
        };
        if pool.slots.len() < COPY_SLOTS {
            let lease = Arc::new(());
            pool.slots.push(CopySlot { textures: textures.clone(), in_use: Arc::downgrade(&lease) });
            (textures, Some(lease))
        } else {
            (textures, None)
        }
    }

    fn encode_copy(
        &mut self,
        surface: usize,
        buffer: &Arc<DmabufBuffer>,
    ) -> Result<([wgpu::Texture; 2], Option<Arc<()>>), String> {
        let spec = buffer.spec;
        let (source, aspects) = self.source(buffer)?;
        let (targets, lease) = self.acquire_copy(surface, buffer.size, spec);
        let mut encoder = self.pending_copy.take().unwrap_or_else(|| {
            self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("dmabuf copy") })
        });
        let full = wgpu::Extent3d { width: buffer.size[0], height: buffer.size[1], depth_or_array_layers: 1 };
        if spec.logical_planes == 2 {
            let [cw, ch] = spec.plane_copy_extent(buffer.size, 1);
            let chroma = wgpu::Extent3d { width: cw, height: ch, depth_or_array_layers: 1 };
            encoder.copy_texture_to_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &source,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::Plane0,
                },
                targets[0].as_image_copy(),
                full,
            );
            encoder.copy_texture_to_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &source,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::Plane1,
                },
                targets[1].as_image_copy(),
                chroma,
            );
        } else if spec.swap_rb {
            self.post.copy_swap_rb_10bit(
                &self.device,
                &mut encoder,
                &source,
                &targets[0],
                buffer.size,
                spec.opaque_alpha,
            );
        } else {
            encoder.copy_texture_to_texture(source.as_image_copy(), targets[0].as_image_copy(), full);
            if spec.opaque_alpha {
                self.post.fill_alpha_one(&self.device, &mut encoder, &targets[0], spec.copy_formats[0]);
            }
        }
        self.pending_copy = Some(encoder);
        self.pending_sources.push((source, aspects));
        Ok((targets, lease))
    }

    #[allow(unsafe_code)]
    fn source(&mut self, buffer: &Arc<DmabufBuffer>) -> Result<(wgpu::Texture, BarrierAspects), String> {
        self.opened.retain(|(live, _, _)| live.strong_count() > 0);
        if let Some((_, texture, aspects)) =
            self.opened.iter().find(|(live, _, _)| std::ptr::eq(live.as_ptr(), Arc::as_ptr(buffer)))
        {
            return Ok((texture.clone(), *aspects));
        }
        let spec = buffer.spec;
        let binding = dmabuf_format::plan_import_binding(
            spec,
            buffer.modifier,
            buffer.planes.len(),
            buffer.same_backing,
            self.modifiers.for_tag(spec.vk_format),
            self.device.features(),
        )?;
        let aspects = dmabuf_format::barrier_aspects(spec, binding);
        let [width, height] = buffer.size;
        let mut desc = pipeline::descriptor(width, height, spec.hal_format);
        desc.usage = wgpu::TextureUsages::COPY_SRC;
        let hal_desc = wgpu::hal::TextureDescriptor {
            label: Some("dmabuf"),
            size: desc.size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: desc.dimension,
            format: desc.format,
            usage: wgpu::TextureUses::COPY_SRC,
            memory_flags: wgpu::hal::MemoryFlags::empty(),
            view_formats: Vec::new(),
        };
        // SAFETY: only the raw device is borrowed, for creating and wrapping the external VkImage.
        let hal = unsafe { self.device.as_hal::<Vulkan>() }.ok_or("dmabufs need wgpu's Vulkan backend")?;
        let raw = vulkan::import_vk_image(&hal, buffer, binding, &hal_desc)?;
        drop(hal);
        // Register as `COPY_SRC` (`VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL`) so wgpu's tracker emits
        // no `UNDEFINED -> TRANSFER_SRC_OPTIMAL` barrier of its own: `flush_batch` brackets every
        // copy batch with explicit `GENERAL <-> TRANSFER_SRC_OPTIMAL` foreign/external
        // queue-family acquire and release barriers that invalidate non-coherent GPU caches.
        // SAFETY: `raw` was created on `self.device` matching `hal_desc`/`desc`, its required wgpu
        // format features passed `plan_import_binding`, and `flush_batch` acquires it before copy.
        let texture = unsafe {
            self.device.create_texture_from_hal::<Vulkan>(raw, &desc, wgpu::TextureUses::COPY_SRC)
        };
        self.opened.push((Arc::downgrade(buffer), texture.clone(), aspects));
        let bytes = |opened: &[(Weak<DmabufBuffer>, wgpu::Texture, BarrierAspects)]| {
            opened.iter().filter_map(|(b, _, _)| b.upgrade()).map(|b| b.bytes()).sum::<u64>()
        };
        while self.opened.len() > OPENED || (self.opened.len() > 1 && bytes(&self.opened) > OPENED_BYTES) {
            self.opened.remove(0);
        }
        Ok((texture, aspects))
    }

    pub(super) fn idle_pool_residency(&self) -> (u64, u32) {
        self.copies.iter().flat_map(|p| &p.slots).filter(|s| s.in_use.strong_count() == 0)
            .flat_map(|s| &s.textures).filter(|t| t.width() > 1 || t.height() > 1)
            .fold((0u64, 0u32), |(b, n), t| (b.saturating_add(u64::from(t.width()) * u64::from(t.height()) * u64::from(t.format().block_copy_size(None).unwrap_or(4))), n.saturating_add(1)))
    }
}