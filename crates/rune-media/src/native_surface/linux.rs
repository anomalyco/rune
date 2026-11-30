//! Dmabufs from another process, read on Rune's Vulkan device.
//!
//! The producer renders BGRA8 frames (`DRM_FORMAT_ARGB8888`) into single-plane, linear
//! (`DRM_FORMAT_MOD_LINEAR`) dmabufs on the GPU at [`import_target`]'s render node, and finishes
//! writing a frame before it pushes it. Rune imports each buffer once and copies a pushed frame
//! into a texture of its own the first time it draws it, then draws that copy as often as it
//! needs, in every window on the same device. Once the GPU has finished the copy, a thread of the
//! importer calls the frame's [`on_read`](Dmabuf::on_read) with `Ok` (no later frame or redraw is
//! needed for that), and the producer may write the buffer again. When the frame can't be shown
//! the callback gets the error instead. A frame replaced before it was drawn is never read and its
//! callback is dropped without running: the next frame's covers it.

use super::*;
use dmabuf_barrier::{AccessMask, BarrierSpec, ExternalQueueFamily, ImageLayout, PipelineStage, TransferPhase};
use pipeline::completion::{OnRead, ReadWorker};
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::Weak;
use std::time::Duration;
use wgpu::hal::api::Vulkan;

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

/// `DRM_FORMAT_ARGB8888`: B, G, R, A bytes in memory, the one format Rune imports.
pub const DRM_FORMAT_ARGB8888: u32 = u32::from_le_bytes(*b"AR24");
/// `DRM_FORMAT_MOD_LINEAR`, the one layout Rune imports.
pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;

/// How many imported buffers an importer keeps, and how many of their bytes: a producer cycles a
/// few buffers per stream.
const OPENED: usize = 16;
const OPENED_BYTES: u64 = 512 << 20;
/// Owned copy targets kept per active surface: enough to avoid stalling against in-flight
/// swapchain frames while capping VRAM well below `KEPT_BINDS`.
const COPY_SLOTS: usize = 3;
/// How long the importer waits for its copy to finish before it gives the frame up.
const READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Where a dmabuf's one plane lies in its file, in bytes.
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
    plane: DmabufPlane,
    size: [u32; 2],
}

impl DmabufBuffer {
    /// A `size` (width, height) buffer of DRM format `fourcc` in `plane`. Only
    /// [`DRM_FORMAT_ARGB8888`] with [`DRM_FORMAT_MOD_LINEAR`] imports; rows must hold the width and
    /// the file the whole plane.
    #[allow(unsafe_code)]
    pub fn new(plane: DmabufPlane, size: [u32; 2], fourcc: u32) -> Result<Self, String> {
        let [width, height] = size;
        if fourcc != DRM_FORMAT_ARGB8888 {
            return Err(format!("dmabuf format {fourcc:#x} isn't ARGB8888"));
        }
        if plane.modifier != DRM_FORMAT_MOD_LINEAR {
            return Err(format!("dmabuf modifier {:#x} isn't linear", plane.modifier));
        }
        if width == 0 || height == 0 || width > 16384 || height > 16384 {
            return Err("dmabuf size must be 1..16384".into());
        }
        if u64::from(plane.stride) < u64::from(width) * 4 {
            return Err(format!("dmabuf rows of {} bytes can't hold {width} pixels", plane.stride));
        }
        // SAFETY: lseek on a descriptor this owns; a dmabuf's end is its size.
        let len = unsafe { libc::lseek(plane.fd.as_raw_fd(), 0, libc::SEEK_END) };
        // SAFETY: as above, back to the start.
        unsafe { libc::lseek(plane.fd.as_raw_fd(), 0, libc::SEEK_SET) };
        let needed = u64::from(plane.offset) + u64::from(plane.stride) * u64::from(height);
        if len < 0 || (len as u64) < needed {
            return Err(format!("dmabuf of {len} bytes can't hold {needed}"));
        }
        Ok(Self { plane, size })
    }

    fn bytes(&self) -> u64 {
        u64::from(self.plane.stride) * u64::from(self.size[1])
    }
}

/// Whether the producer has heard about its frame.
enum Release {
    /// It didn't ask to.
    Unasked,
    Waiting(OnRead),
    /// It has, and may be writing the buffer again.
    Told,
}

type CopyEntry = (wgpu::Device, wgpu::Texture, Option<Arc<()>>);

struct DmabufState {
    release: Mutex<Release>,
    /// Rune's copy on each device that has drawn the frame, plus an optional pool lease that
    /// keeps a pooled copy target from being overwritten while this frame is alive.
    copies: Mutex<Vec<CopyEntry>>,
}

impl DmabufState {
    /// Moves to `Told`, handing back the callback if one waited.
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
}

impl Dmabuf {
    pub fn new(buffer: Arc<DmabufBuffer>) -> Self {
        Self {
            buffer,
            state: Arc::new(DmabufState {
                release: Mutex::new(Release::Unasked),
                copies: Mutex::new(Vec::new()),
            }),
        }
    }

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

    pub(crate) fn size(&self) -> [u32; 2] {
        self.buffer.size
    }

    /// Moves to `Told`, handing back the callback if one waited.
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

/// The GPU the last window Rune made draws on, once one has been made with a Vulkan device that
/// imports dmabufs (`VK_EXT_external_memory_dma_buf` and `VK_EXT_image_drm_format_modifier`);
/// None before, or when it can't.
pub fn import_target() -> Option<ImportTarget> {
    crate::lock::lock(&TARGET).clone()
}

/// Remembers `device`'s GPU for [`import_target`].
pub(crate) fn note_device(device: &wgpu::Device) {
    let target = device.features().contains(wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF).then(|| ImportTarget { render_node: render_node(device) });
    *crate::lock::lock(&TARGET) = target;
}

#[allow(unsafe_code)]
fn render_node(device: &wgpu::Device) -> Option<String> {
    use ash::vk;
    // SAFETY: the raw handles are only queried.
    let hal = unsafe { device.as_hal::<Vulkan>() }?;
    let instance = hal.shared_instance().raw_instance();
    let physical = hal.raw_physical_device();
    // SAFETY: plain queries on live handles; the DRM properties are only chained in when the
    // device has the extension.
    unsafe {
        let extensions = instance.enumerate_device_extension_properties(physical).ok()?;
        if !extensions.iter().any(|e| e.extension_name_as_c_str() == Ok(ash::ext::physical_device_drm::NAME)) {
            return None;
        }
        let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
        let mut props = vk::PhysicalDeviceProperties2::default().push_next(&mut drm);
        instance.get_physical_device_properties2(physical, &mut props);
        (drm.has_render == vk::TRUE).then(|| format!("/dev/dri/renderD{}", drm.render_minor))
    }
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
) -> Result<([wgpu::Texture; 2], bool), String> {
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
    texture: wgpu::Texture,
    /// Weak handle to the `Dmabuf` frame currently using this slot; `strong_count() == 0` means
    /// no live frame (in any window or in-flight submission) still references this texture.
    in_use: Weak<()>,
}

struct CopyPool {
    surface: usize,
    size: [u32; 2],
    slots: Vec<CopySlot>,
}

struct PendingCopy {
    surface: usize,
    state: Arc<DmabufState>,
    texture: wgpu::Texture,
    lease: Option<Arc<()>>,
}

pub(crate) struct Importer {
    /// The thread that waits for each copy and tells its producer; dropped before `device`.
    reads: ReadWorker<(wgpu::SubmissionIndex, OnRead)>,
    device: wgpu::Device,
    /// Graphics/transfer queue family of `device`, for external queue-family ownership transfers.
    queue_family_index: u32,
    /// Whether `VK_EXT_queue_family_foreign` is enabled on `device` or we fall back to
    /// `VK_QUEUE_FAMILY_EXTERNAL` + a global memory barrier.
    external_queue_family: ExternalQueueFamily,
    opened: Vec<(Weak<DmabufBuffer>, wgpu::Texture)>,
    /// Per-surface pool of owned copy targets, sized lazily up to `COPY_SLOTS`.
    copies: Vec<CopyPool>,
    /// Dmabuf copies batched across one `prepare()` call, submitted together in `flush_batch`.
    pending_copy: Option<wgpu::CommandEncoder>,
    /// Imported dmabuf textures read by `pending_copy`, acquired before and released after the
    /// batched copies in `flush_batch`.
    pending_sources: Vec<wgpu::Texture>,
    /// Frames encoded into `pending_copy`, published to `DmabufState::copies` and handed to
    /// `reads` only after `flush_batch` submits `pending_copy`.
    pending_batch: Vec<PendingCopy>,
}

impl Drop for Importer {
    fn drop(&mut self) {
        self.pending_copy = None;
        self.pending_sources.clear();
        self.pending_batch.clear();
        self.stop();
    }
}

impl Importer {
    #[allow(unsafe_code)]
    fn new(device: &wgpu::Device) -> Result<Self, String> {
        if !device.features().contains(wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF) {
            return Err("this GPU device doesn't import dmabufs".into());
        }
        let (queue_family_index, external_queue_family) = {
            // SAFETY: only queries immutable Vulkan queue-family and enabled-extension metadata.
            let hal = unsafe { device.as_hal::<Vulkan>() }
                .ok_or("dmabufs need wgpu's Vulkan backend")?;
            let has_foreign = hal
                .enabled_device_extensions()
                .contains(&ash::ext::queue_family_foreign::NAME);
            (hal.queue_family_index(), ExternalQueueFamily::from_extension_support(has_foreign))
        };
        let reads = ReadWorker::spawn_device("rune-dmabuf-read", device.clone(), READ_TIMEOUT)
            .map_err(|e| format!("start the dmabuf read thread: {e}"))?;
        Ok(Self {
            reads,
            device: device.clone(),
            queue_family_index,
            external_queue_family,
            opened: Vec::new(),
            copies: Vec::new(),
            pending_copy: None,
            pending_sources: Vec::new(),
            pending_batch: Vec::new(),
        })
    }

    /// Stops and joins the dmabuf read thread before its device is torn down.
    pub(crate) fn stop(&mut self) {
        self.reads.stop();
    }

    /// Encodes a raw Vulkan command buffer with queue-family ownership transfer and cache
    /// barriers (`Acquire` before the copy batch or `Release` after it) for `images`.
    #[allow(unsafe_code)]
    fn encode_barrier(
        &self,
        images: &[ash::vk::Image],
        phase: TransferPhase,
    ) -> Option<wgpu::CommandBuffer> {
        use ash::vk;
        if images.is_empty() {
            return None;
        }
        let spec = BarrierSpec::plan(phase, self.external_queue_family, self.queue_family_index);
        let range = vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        };
        let image_barriers: Vec<vk::ImageMemoryBarrier<'_>> = images
            .iter()
            .map(|&image| {
                vk::ImageMemoryBarrier::default()
                    .src_access_mask(vk_access(spec.src_access))
                    .dst_access_mask(vk_access(spec.dst_access))
                    .old_layout(vk_layout(spec.old_layout))
                    .new_layout(vk_layout(spec.new_layout))
                    .src_queue_family_index(spec.src_queue_family)
                    .dst_queue_family_index(spec.dst_queue_family)
                    .image(image)
                    .subresource_range(range)
            })
            .collect();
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
        let mut recorded = false;
        // SAFETY: `encoder` is fresh and used exclusively through `as_hal_mut` (never mixed with
        // wgpu encoding calls), and we neither end nor destroy its open recording `VkCommandBuffer`;
        // `cmd_buf` records on `hal_device`'s queue family, every image in `image_barriers` is a
        // live external-memory `VkImage` on this device with `TRANSFER_SRC` usage and a single
        // color mip/layer, and `spec` matches Vulkan barrier stage/access/layout/queue-family rules.
        unsafe {
            encoder.as_hal_mut::<Vulkan, _, _>(|hal_enc| {
                if let Some(hal_enc) = hal_enc {
                    let cmd_buf = hal_enc.raw_handle();
                    hal_device.raw_device().cmd_pipeline_barrier(
                        cmd_buf,
                        vk_stage(spec.src_stage),
                        vk_stage(spec.dst_stage),
                        vk::DependencyFlags::empty(),
                        memory_barriers,
                        &[],
                        &image_barriers,
                    );
                    recorded = true;
                }
            });
        }
        drop(hal_device);
        recorded.then(|| encoder.finish())
    }

    /// Submits any batched dmabuf copies in a single `queue.submit` bracketed by Vulkan
    /// foreign/external queue-family acquire and release barriers, publishes their copies to each
    /// `Dmabuf`, and schedules one `ReadWorker` wait for all waiting `on_read` callbacks.
    #[allow(unsafe_code)]
    pub(crate) fn flush_batch(&mut self, queue: &wgpu::Queue) {
        let Some(encoder) = self.pending_copy.take() else {
            self.pending_sources.clear();
            self.pending_batch.clear();
            return;
        };
        let sources = std::mem::take(&mut self.pending_sources);
        let batch = std::mem::take(&mut self.pending_batch);
        let raw_images: Vec<ash::vk::Image> = sources
            .iter()
            .filter_map(|tex| {
                // SAFETY: only reads the raw `VkImage` handle without mutating or destroying it;
                // the guard drops before barrier encoding begins.
                let hal = unsafe { tex.as_hal::<Vulkan>() }?;
                // SAFETY: `hal` is a live Vulkan texture owned by `self.device`.
                Some(unsafe { hal.raw_handle() })
            })
            .collect();
        let unique_images = dmabuf_barrier::dedup_handles(&raw_images);
        let acquire = self.encode_barrier(&unique_images, TransferPhase::Acquire);
        let copy = encoder.finish();
        let release = self.encode_barrier(&unique_images, TransferPhase::Release);
        let mut cmds = Vec::with_capacity(3);
        if let Some(cmd) = acquire {
            cmds.push(cmd);
        }
        cmds.push(copy);
        if let Some(cmd) = release {
            cmds.push(cmd);
        }
        let submission = queue.submit(cmds);
        // `copy` keeps every source `wgpu::Texture` alive in wgpu's submission tracker until the
        // entire `[acquire, copy, release]` submission completes on the GPU.
        drop(sources);
        let mut callbacks = Vec::new();
        for item in batch {
            crate::lock::lock(&item.state.copies).push((self.device.clone(), item.texture, item.lease));
            if let Some(f) = item.state.tell() {
                callbacks.push(f);
            }
        }
        if callbacks.is_empty() {
            return;
        }
        let on_read: OnRead = match <[OnRead; 1]>::try_from(callbacks) {
            Ok([only]) => only,
            Err(callbacks) => Box::new(move |result| {
                for f in callbacks {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(result.clone()))).ok();
                }
            }),
        };
        if let Err((_, f)) = self.reads.send((submission, on_read)) {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                f(Err("wait for the dmabuf copy: the dmabuf read thread stopped".into()));
            }))
            .ok();
        }
    }

    /// Rune's copy of `frame` on this device, made the first time; the producer hears once the
    /// GPU has finished it. Returns the textures and whether they belong to this importer's pool.
    fn import(&mut self, queue: &wgpu::Queue, surface: usize, frame: &Dmabuf, batch: bool) -> Result<([wgpu::Texture; 2], bool), String> {
        if let Some((_, copy, lease)) = crate::lock::lock(&frame.state.copies).iter().find(|(d, _, _)| *d == self.device) {
            // Another window on the same device may have copied this frame into its own pool;
            // only mark it reusable when it belongs to this importer's pool so we never pin
            // another window's pooled texture inside this renderer's `Prepared::binds`.
            let reusable = lease.is_some()
                && self.copies.iter().any(|p| p.surface == surface && p.slots.iter().any(|s| s.texture == *copy));
            return Ok(([copy.clone(), copy.clone()], reusable));
        }
        if let Some(pending) = self.pending_batch.iter().find(|p| Arc::ptr_eq(&p.state, &frame.state)) {
            let reusable = pending.lease.is_some() && pending.surface == surface;
            return Ok(([pending.texture.clone(), pending.texture.clone()], reusable));
        }
        if frame.told() {
            return Err("the producer may be writing this dmabuf again; another GPU device read it first".into());
        }
        let (copy, lease) = self.encode_copy(surface, &frame.buffer)?;
        let reusable = lease.is_some();
        self.pending_batch.push(PendingCopy { surface, state: frame.state.clone(), texture: copy.clone(), lease });
        if !batch {
            self.flush_batch(queue);
        }
        Ok(([copy.clone(), copy], reusable))
    }

    /// Lets go of buffers whose producer and frames are all gone, and copy pools for surfaces no
    /// longer live. Returns true when any buffer or copy pool was dropped.
    pub(crate) fn forget_gone(&mut self, mut is_live_dmabuf: impl FnMut(usize) -> bool) -> bool {
        let before = self.opened.len() + self.copies.len();
        self.opened.retain(|(live, _)| live.strong_count() > 0);
        self.copies.retain(|p| is_live_dmabuf(p.surface));
        self.opened.len() + self.copies.len() < before
    }

    fn acquire_copy(&mut self, surface: usize, size: [u32; 2]) -> (wgpu::Texture, Option<Arc<()>>) {
        let i = match self.copies.iter().position(|p| p.surface == surface) {
            Some(i) => i,
            None => {
                self.copies.push(CopyPool { surface, size, slots: Vec::new() });
                self.copies.len() - 1
            }
        };
        let pool = &mut self.copies[i];
        if pool.size != size {
            pool.size = size;
            pool.slots.clear();
        }
        // Prefer an idle slot and rotate it to the back so slots cycle evenly.
        if let Some(i) = pool.slots.iter().position(|s| s.in_use.strong_count() == 0) {
            let mut slot = pool.slots.remove(i);
            let lease = Arc::new(());
            slot.in_use = Arc::downgrade(&lease);
            let texture = slot.texture.clone();
            pool.slots.push(slot);
            return (texture, Some(lease));
        }
        let mut desc = pipeline::descriptor(size[0], size[1], wgpu::TextureFormat::Bgra8Unorm);
        desc.usage |= wgpu::TextureUsages::COPY_DST;
        let texture = self.device.create_texture(&desc);
        if pool.slots.len() < COPY_SLOTS {
            let lease = Arc::new(());
            pool.slots.push(CopySlot { texture: texture.clone(), in_use: Arc::downgrade(&lease) });
            (texture, Some(lease))
        } else {
            // All pooled slots are held by live frames (e.g. another window or a burst of
            // in-flight submissions): allocate a one-shot texture so we never overwrite one in use.
            (texture, None)
        }
    }

    fn encode_copy(
        &mut self,
        surface: usize,
        buffer: &Arc<DmabufBuffer>,
    ) -> Result<(wgpu::Texture, Option<Arc<()>>), String> {
        let source = self.source(buffer)?;
        let (texture, lease) = self.acquire_copy(surface, buffer.size);
        let size = wgpu::Extent3d { width: buffer.size[0], height: buffer.size[1], depth_or_array_layers: 1 };
        let encoder = self.pending_copy.get_or_insert_with(|| {
            self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("dmabuf copy") })
        });
        encoder.copy_texture_to_texture(source.as_image_copy(), texture.as_image_copy(), size);
        self.pending_sources.push(source);
        Ok((texture, lease))
    }

    /// `buffer` as a texture on this device, imported the first time it's drawn.
    #[allow(unsafe_code)]
    fn source(&mut self, buffer: &Arc<DmabufBuffer>) -> Result<wgpu::Texture, String> {
        self.opened.retain(|(live, _)| live.strong_count() > 0);
        if let Some((_, texture)) = self.opened.iter().find(|(live, _)| std::ptr::eq(live.as_ptr(), Arc::as_ptr(buffer))) {
            return Ok(texture.clone());
        }
        let [width, height] = buffer.size;
        let mut desc = pipeline::descriptor(width, height, wgpu::TextureFormat::Bgra8Unorm);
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
        let plane = &buffer.plane;
        let fd = plane.fd.try_clone().map_err(|e| format!("dup dmabuf: {e}"))?;
        // SAFETY: only the raw device is borrowed, for the import.
        let hal = unsafe { self.device.as_hal::<Vulkan>() }.ok_or("dmabufs need wgpu's Vulkan backend")?;
        // SAFETY: `fd` is a linear single-plane ARGB8888 dmabuf of `width` × `height` whose rows,
        // offset and length `DmabufBuffer::new` checked; the device has
        // `VULKAN_EXTERNAL_MEMORY_DMA_BUF` (`Importer::new`).
        let raw = unsafe { hal.texture_from_dmabuf_fd(fd, &hal_desc, plane.modifier, u64::from(plane.stride), u64::from(plane.offset)) }
            .map_err(|e| format!("import dmabuf: {e}"))?;
        drop(hal);
        // Register as `COPY_SRC` (`VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL`) so wgpu's tracker emits
        // no `UNDEFINED -> TRANSFER_SRC_OPTIMAL` barrier of its own: `flush_batch` brackets every
        // copy batch with explicit `GENERAL <-> TRANSFER_SRC_OPTIMAL` foreign/external
        // queue-family acquire and release barriers that invalidate non-coherent GPU caches.
        // SAFETY: `raw` was made on this device from `hal_desc`, which matches `desc`, and
        // `flush_batch` acquires `raw` into `TRANSFER_SRC_OPTIMAL` before every wgpu copy.
        let texture = unsafe { self.device.create_texture_from_hal::<Vulkan>(raw, &desc, wgpu::TextureUses::COPY_SRC) };
        self.opened.push((Arc::downgrade(buffer), texture.clone()));
        let bytes = |opened: &[(Weak<DmabufBuffer>, wgpu::Texture)]| opened.iter().filter_map(|(b, _)| b.upgrade()).map(|b| b.bytes()).sum::<u64>();
        while self.opened.len() > OPENED || (self.opened.len() > 1 && bytes(&self.opened) > OPENED_BYTES) {
            self.opened.remove(0);
        }
        Ok(texture)
    }
}
