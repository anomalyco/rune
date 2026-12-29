//! Android `AHardwareBuffer` external-texture import on Rune's Vulkan device.
//!
//! MediaCodec (`ImageReader` / `AImageReader` -> `AImage_getHardwareBuffer`), GLES, Camera2, and
//! Vulkan producers wrap an `AHardwareBuffer*` in [`HardwareBuffer`] (attaching an optional
//! Android `sync_file` acquire fence and [`on_release`](HardwareBuffer::on_release) callback) and
//! push it via [`NativeSurface::push_gpu_frame`] or [`NativeSurface::push_hardware_buffer`].
//!
//! Rune imports the buffer via `VK_ANDROID_external_memory_android_hardware_buffer`:
//! - Known RGB formats with linear-filterable `SAMPLED_IMAGE` (`R8G8B8A8_UNORM`,
//!   `R8G8B8X8_UNORM`, `R16G16B16A16_FLOAT`, `R10G10B10A2_UNORM`) are sampled directly in place
//!   as `TextureUses::RESOURCE` (`SHADER_READ_ONLY_OPTIMAL`) with zero intermediate copy or blit
//!   (`R8G8B8X8_UNORM` forces alpha to `1.0` via `VkImageView` component swizzle) and cached by
//!   AHB allocation identity across `ImageReader` cycles.
//! - Known RGB formats advertising `TRANSFER_SRC` without linear-filterable `SAMPLED_IMAGE` fall
//!   back to copying into a 3-slot pooled `rune_gpu::Texture`. The copy path is also preferred when
//!   `ImportCapabilities::prefer_copy` is set (Imagination PowerVR adapters, or overridden via
//!   `RUNE_AHB_FORCE_COPY`) and `TRANSFER_SRC` is advertised, avoiding corrupted direct sampling of
//!   GLES-written buffers. Reported 8-bit `*_SRGB` Vulkan formats are imported through their UNORM
//!   twin so the video shader does not decode sRGB twice.
//! - Opaque/vendor-tiled MediaCodec YUV buffers (`VK_FORMAT_UNDEFINED` + `VkExternalFormatANDROID`)
//!   and YCbCr formats (`Y8Cb8Cr8_420`, `YCbCr_P010`, `IMPLEMENTATION_DEFINED`) are sampled directly
//!   in place by ungraded [`SurfaceRenderer`] draws through an immutable
//!   `VkSamplerYcbcrConversion` `COMBINED_IMAGE_SAMPLER` (cached by AHB allocation identity) when
//!   `samplerYcbcrConversion` is enabled and neither `ImportCapabilities::prefer_copy` (PowerVR /
//!   `RUNE_AHB_FORCE_COPY`) nor [`HardwareBuffer::prefer_copy`] is set. Otherwise — and for
//!   standalone [`SurfaceImporter::import`] / [`ExternalSurface`] callers, active color-grading
//!   overrides, or if direct-YCbCr setup fails — Rune reuses cached imported
//!   `VkImage`/`VkDeviceMemory`/`VkImageView` handles and blits via a raw Vulkan
//!   `VkSamplerYcbcrConversion` pass into a 3-slot pooled `rune_gpu::Texture` with zero CPU readback.
//! - Protected buffers (`AHARDWAREBUFFER_USAGE_PROTECTED_CONTENT`) are explicitly rejected because
//!   non-protected Vulkan queues can neither sample nor blit them.
//! - Direct-sampled frames (RGB and YCbCr/external) stay retained so Rune can redraw without
//!   copying: `AHardwareBuffer_release` and `on_release` run once the frame is retired (replaced,
//!   cleared, or dropped) and every GPU submission sampling it completes. Copy/blit-fallback
//!   frames release as soon as the copy/blit submission completes (or immediately on drop, clear,
//!   skip, or validation/import error). Tight `AImageReader` pools can set
//!   [`HardwareBuffer::prefer_copy`]`(true)` to request prompt copy/blit recycling.

pub(crate) mod abi;
mod acquire;
mod blit_target;
mod importer;
mod ndk;
mod vulkan;
mod ycbcr_blit;
mod ycbcr_direct;

use super::*;
use abi::ValidatedAhbDesc;
pub(crate) use importer::Importer;
pub(crate) use ycbcr_direct::{
    DirectYcbcrBinding, YcbcrPipelineCache, bind_group as ycbcr_bind_group,
};
use std::ffi::c_void;
use std::os::fd::OwnedFd;

pub use abi::{
    AHARDWAREBUFFER_FORMAT_BLOB, AHARDWAREBUFFER_FORMAT_IMPLEMENTATION_DEFINED,
    AHARDWAREBUFFER_FORMAT_R5G6B5_UNORM, AHARDWAREBUFFER_FORMAT_R8G8B8_UNORM,
    AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM, AHARDWAREBUFFER_FORMAT_R8G8B8X8_UNORM,
    AHARDWAREBUFFER_FORMAT_R10G10B10A2_UNORM, AHARDWAREBUFFER_FORMAT_R16G16B16A16_FLOAT,
    AHARDWAREBUFFER_FORMAT_Y8CB8CR8_420, AHARDWAREBUFFER_FORMAT_YCBCR_P010,
    AHARDWAREBUFFER_USAGE_GPU_FRAMEBUFFER, AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE,
    AHARDWAREBUFFER_USAGE_PROTECTED_CONTENT, AHardwareBufferDesc, ImportCapabilities,
};

const _: () = {
    assert!(abi::VK_QUEUE_FAMILY_EXTERNAL == rune_gpu::vk::QUEUE_FAMILY_EXTERNAL);
    assert!(abi::VK_QUEUE_FAMILY_FOREIGN_EXT == rune_gpu::vk::QUEUE_FAMILY_FOREIGN_EXT);
};

type CopyEntry = (rune_gpu::Device, [rune_gpu::Texture; 2], Option<Arc<()>>, SurfaceImportPath);

/// Result of importing an Android `AHardwareBuffer` onto a `rune_gpu::Device`.
pub(crate) struct ImportedAhb {
    pub(crate) textures: [rune_gpu::Texture; 2],
    pub(crate) lease: Option<Arc<()>>,
    pub(crate) ycbcr: Option<DirectYcbcrBinding>,
    pub(crate) path: SurfaceImportPath,
}

/// Live direct-sampled Vulkan AHB binding attached to a [`HardwareBufferState`].
///
/// Field order matters: `textures` and `lease` drop before `HardwareBufferState::ahb`
/// (`AHardwareBuffer_release`) and `HardwareBufferState::release` (`on_release`). Any unsubmitted
/// binary `wait_sem` is destroyed in `Drop`.
pub(super) struct DirectSampleState {
    pub(super) device: rune_gpu::Device,
    pub(super) textures: [rune_gpu::Texture; 2],
    pub(super) raw_image: rune_gpu::vk::Image,
    pub(super) external_queue_family: abi::ExternalQueueFamily,
    pub(super) queue_family_index: u32,
    pub(super) lease: Option<Arc<()>>,
    pub(super) ycbcr: Option<DirectYcbcrBinding>,
    pub(super) wait_sem: Option<rune_gpu::vk::Semaphore>,
}

impl Drop for DirectSampleState {
    fn drop(&mut self) {
        if let Some(sem) = self.wait_sem.take() {
            acquire::destroy_semaphores(&self.device, vec![sem]);
        }
    }
}

pub(super) struct HardwareBufferState {
    // Field order matters: `copies` and `direct` drop first (releasing textures, cache leases,
    // and any unsubmitted wait semaphore), then `ahb` calls `AHardwareBuffer_release`, and finally
    // `release` fires the producer's `on_release` callback strictly after AHB release.
    pub(super) copies: Mutex<Vec<CopyEntry>>,
    pub(super) direct: Mutex<Option<DirectSampleState>>,
    ahb: Mutex<Option<Arc<ndk::OwnedAhb>>>,
    release: Mutex<Option<Arc<release::ReleaseGuard>>>,
}

impl HardwareBufferState {
    pub(super) fn borrow_ahb(&self) -> Option<Arc<ndk::OwnedAhb>> {
        crate::native_surface::lock::lock(&self.ahb).clone()
    }

    pub(super) fn take_ahb(&self) -> Option<Arc<ndk::OwnedAhb>> {
        crate::native_surface::lock::lock(&self.ahb).take()
    }

    pub(super) fn take_release(&self) -> Option<Arc<release::ReleaseGuard>> {
        crate::native_surface::lock::lock(&self.release).take()
    }
}

/// Safe RAII handle to an Android `AHardwareBuffer` frame pushed onto [`NativeSurface`].
pub struct HardwareBuffer {
    desc: AHardwareBufferDesc,
    pub(super) validated: ValidatedAhbDesc,
    pub(super) state: Arc<HardwareBufferState>,
    pub(super) acquire: Option<fence::SyncFileFence>,
    color: ColorInfo,
    pub(super) explicit_color: Option<ColorInfo>,
    pub(super) explicit_full_range: Option<bool>,
    hdr_peak_nits: Option<f32>,
    prefer_copy: bool,
}

impl std::fmt::Debug for HardwareBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HardwareBuffer")
            .field("size", &self.validated.size)
            .field("ahb_format", &self.desc.format)
            .field("usage", &self.desc.usage)
            .field("color", &self.color)
            .field("has_acquire_fence", &self.acquire.is_some())
            .field("has_on_release", &crate::native_surface::lock::lock(&self.state.release).is_some())
            .finish()
    }
}

impl HardwareBuffer {
    /// Retains a borrowed Android `AHardwareBuffer*` via `AHardwareBuffer_acquire` (does not
    /// consume the caller's reference) and validates its `AHardwareBuffer_Desc`.
    ///
    /// Releases the retained reference automatically on `Drop` or on any validation/import error.
    ///
    /// # Safety
    /// When non-null, `raw` must be a live `AHardwareBuffer*` safe to pass to
    /// `AHardwareBuffer_acquire` and `AHardwareBuffer_describe`. Its pixels must remain unmodified
    /// until the [`on_release`](Self::on_release) callback fires (or after its acquire fence
    /// signals, if one is attached).
    #[allow(unsafe_code)]
    pub unsafe fn from_raw(raw: *mut c_void) -> Result<Self, String> {
        // SAFETY: caller upholds `OwnedAhb::from_raw_retain`'s liveness preconditions.
        let (owned, desc) = unsafe { ndk::OwnedAhb::from_raw_retain(raw) }?;
        Self::from_parts(owned, desc)
    }

    /// Takes ownership of an already-acquired Android `AHardwareBuffer*` without calling
    /// `AHardwareBuffer_acquire`, validating its `AHardwareBuffer_Desc`.
    ///
    /// Releases the buffer via `AHardwareBuffer_release` on `Drop` or if validation fails; the
    /// caller must not release `raw` after calling this function (if `raw` is null or API < 26,
    /// nothing was released).
    ///
    /// # Safety
    /// When non-null, `raw` must be a live `AHardwareBuffer*` carrying an owned +1 reference
    /// transferred to Rune.
    #[allow(unsafe_code)]
    pub unsafe fn from_raw_owned(raw: *mut c_void) -> Result<Self, String> {
        // SAFETY: caller transfers an owned +1 reference to `OwnedAhb`.
        let (owned, desc) = unsafe { ndk::OwnedAhb::from_raw_owned(raw) }?;
        Self::from_parts(owned, desc)
    }

    fn from_parts(owned: ndk::OwnedAhb, desc: AHardwareBufferDesc) -> Result<Self, String> {
        // If `validate_desc` fails, `owned` drops here and calls `AHardwareBuffer_release`.
        let validated = abi::validate_desc(&desc)?;
        let color = ColorInfo { transfer: validated.default_transfer, ..ColorInfo::default() };
        Ok(Self {
            desc,
            validated,
            state: Arc::new(HardwareBufferState {
                copies: Mutex::new(Vec::new()),
                direct: Mutex::new(None),
                ahb: Mutex::new(Some(Arc::new(owned))),
                release: Mutex::new(None),
            }),
            acquire: None,
            color,
            explicit_color: None,
            explicit_full_range: None,
            hdr_peak_nits: None,
            prefer_copy: false,
        })
    }

    /// Waits on an Android `sync_file` fd before copying or blitting this `AHardwareBuffer` (GPU
    /// wait when `VK_KHR_external_semaphore_fd` is enabled; off-UI-thread `poll(2)` fallback
    /// otherwise).
    pub fn acquire_fence(mut self, fd: OwnedFd) -> Self {
        self.acquire = Some(fence::SyncFileFence::new(fd));
        self
    }

    /// Attaches a [`ProducerFence`], replacing any previously attached fence.
    pub fn with_producer_fence(mut self, fence: ProducerFence) -> Self {
        self.acquire = Some(fence.into_sync_file());
        self
    }

    /// Whether this frame carries a producer acquire fence.
    pub fn has_producer_fence(&self) -> bool {
        self.acquire.is_some()
    }

    /// Overrides the frame's [`ColorInfo`] (matrix, transfer, gamut).
    pub fn with_color(mut self, color: ColorInfo) -> Self {
        self.color = color;
        self.explicit_color = Some(color);
        self
    }

    /// Overrides YCbCr quantization range (`true` = full, `false` = limited/narrow) for
    /// `VkSamplerYcbcrConversion` blits. When unset, Vulkan's `suggestedYcbcrRange` is used.
    pub fn with_full_range(mut self, full_range: bool) -> Self {
        self.explicit_full_range = Some(full_range);
        self
    }

    /// Attaches an explicit HDR content peak luminance in `cd/m²` (nits) for BT.2390 tone mapping
    /// of `Transfer::Pq` / `Transfer::Hlg` frames.
    pub fn with_hdr_peak_nits(mut self, peak_nits: f32) -> Self {
        self.hdr_peak_nits = Some(hdr::sanitize_peak_nits(peak_nits));
        self
    }

    /// Hints whether Rune should prefer copying or blitting this frame into its 3-slot pooled
    /// texture instead of direct-sampling it in place (`false` by default).
    ///
    /// Tight `AImageReader` pools can pass `true` so [`on_release`](Self::on_release) fires once
    /// the GPU copy/blit finishes rather than waiting for a replacement frame. This is a hint: for
    /// standard RGB formats without `TRANSFER_SRC`, Rune falls back to direct sampling instead of
    /// failing, keeping the buffer retained until retired and GPU sampling completes.
    pub fn prefer_copy(mut self, prefer_copy: bool) -> Self {
        self.prefer_copy = prefer_copy;
        self
    }

    /// Whether [`Self::prefer_copy`] is enabled for this frame.
    #[must_use]
    pub fn prefers_copy(&self) -> bool {
        self.prefer_copy
    }

    /// Runs `f` once when Rune is done reading this `AHardwareBuffer` (and after Rune has called
    /// `AHardwareBuffer_release`) — including on drop, push validation error, import error,
    /// `NativeSurface::clear`, or superseding push before draw.
    ///
    /// For direct-sampled RGB and YCbCr/external frames, `f` fires only after the frame is retired
    /// (replaced, cleared, or dropped) and its last GPU sampling submission completes. For
    /// copy/blit-fallback frames (including [`Self::prefer_copy`]`(true)`, PowerVR, and standalone
    /// [`SurfaceImporter::import`]), `f` fires once the GPU copy/blit completes.
    pub fn on_release(self, f: impl FnOnce() + Send + 'static) -> Self {
        self.set_release_guard(Arc::new(release::ReleaseGuard::new(f)));
        self
    }

    pub(crate) fn set_release_guard(&self, guard: Arc<release::ReleaseGuard>) {
        let prev = crate::native_surface::lock::lock(&self.state.release).replace(guard);
        if let Some(prev) = prev {
            release::disarm_if_unique(prev);
        }
    }

    /// Buffer dimensions `[width, height]` in pixels.
    pub fn size(&self) -> [u32; 2] {
        self.validated.size
    }

    /// Raw `AHardwareBuffer_Desc` queried from `AHardwareBuffer_describe`.
    pub fn desc(&self) -> AHardwareBufferDesc {
        self.desc
    }

    /// Raw Android `AHardwareBuffer_Format` code from `AHardwareBuffer_describe`.
    pub fn ahb_format(&self) -> u32 {
        self.desc.format
    }

    /// Effective Rune [`Format`] for `Frame` / `ImportedSurface`.
    pub fn format(&self) -> Format {
        self.validated.surface_format
    }

    /// Effective [`ColorInfo`] for this frame.
    pub fn color(&self) -> ColorInfo {
        self.color
    }

    /// Configured sanitized HDR content peak luminance in `cd/m²` (nits), if set.
    pub fn hdr_peak_nits(&self) -> Option<f32> {
        self.hdr_peak_nits
    }
}

impl NativeSurface {
    /// Shows the frame in an Android `AHardwareBuffer` (`android::HardwareBuffer`), imported on
    /// Rune's Vulkan device the first time it draws.
    pub fn push_hardware_buffer(
        &self,
        frame: HardwareBuffer,
        frame_id: u64,
    ) -> Result<(), String> {
        self.push_hardware_buffer_oriented(frame, frame_id, Orient::UP)
    }

    /// Like [`Self::push_hardware_buffer`], turning or flipping the frame with `orient` while
    /// sampling. Placement uses `orient.upright(size)`; see [`Orient`].
    pub fn push_hardware_buffer_oriented(
        &self,
        frame: HardwareBuffer,
        frame_id: u64,
        orient: Orient,
    ) -> Result<(), String> {
        validate_orient(orient)?;
        let (size, format, color) = (frame.size(), frame.format(), frame.color());
        gpu_frame::validate_gpu_size(size)?;
        let hdr_peak_nits =
            gpu_frame::resolve_hdr_peak_nits(color.transfer, frame.hdr_peak_nits(), || None);
        self.replace(Frame::from_source(
            frame_id,
            Source::HardwareBuffer(frame),
            size,
            format,
            color,
            hdr_peak_nits,
            orient,
            crate::frame::FrameStorageKind::Gpu,
        ));
        Ok(())
    }
}

static CAPS: Mutex<Option<ImportCapabilities>> = Mutex::new(None);

/// Vulkan `AHardwareBuffer` import capabilities of the last presented Rune window device, or
/// `None` before a window device is noted.
pub fn import_capabilities() -> Option<ImportCapabilities> {
    *crate::native_surface::lock::lock(&CAPS)
}

/// Queries Vulkan `AHardwareBuffer` import capabilities on `device`.
pub fn import_capabilities_for_device(device: &rune_gpu::Device) -> ImportCapabilities {
    vulkan::query_device_capabilities(device)
}

/// True when `libandroid.so` provides the API 26+ `AHardwareBuffer` symbols and the last noted
/// Rune window device supports `VK_ANDROID_external_memory_android_hardware_buffer`.
pub fn is_supported() -> bool {
    ndk::is_available() && import_capabilities().is_some_and(ImportCapabilities::can_import)
}

/// Remembers `device`'s Android AHB import capabilities for [`import_capabilities`].
pub(crate) fn note_device(device: &rune_gpu::Device) {
    *crate::native_surface::lock::lock(&CAPS) = Some(import_capabilities_for_device(device));
}

/// Imports `frame` onto `device` through the per-device `Importer` in `slot`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn import(
    slot: &mut Option<Importer>,
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    surface: usize,
    frame: &HardwareBuffer,
    max_texture_dimension_2d: u32,
    batch: bool,
    allow_direct_ycbcr: bool,
) -> Result<fence::ImportStep<ImportedAhb>, String> {
    let result = if frame.size().iter().any(|v| *v > max_texture_dimension_2d) {
        Err("video dimensions exceed this GPU device's texture limit".into())
    } else {
        match slot {
            Some(importer) => Ok(importer),
            empty => Importer::new(device).map(|importer| empty.insert(importer)),
        }
        .and_then(|importer| importer.import(queue, surface, frame, batch, allow_direct_ycbcr))
    };
    if result.is_err() && crate::native_surface::lock::lock(&frame.state.direct).is_none() {
        // Release NDK AHB refcount before firing `on_release` on failure, unless another device
        // already holds a live direct-sampled import of this frame.
        drop(frame.state.take_ahb());
        drop(frame.state.take_release());
    }
    result
}

/// Acquire/release barrier command buffers bracketing a `SurfaceRenderer::submit` or
/// `SurfaceImporter::submit` that samples one or more direct-imported Android `AHardwareBuffer`s.
pub(crate) struct DirectBarriers {
    acquire: Option<rune_gpu::CommandBuffer>,
    release: Option<rune_gpu::CommandBuffer>,
}

/// Stages any pending `sync_file` wait semaphores on `queue` and records matching
/// `FOREIGN/EXTERNAL <-> graphics_qfi` acquire and release barriers for all direct-sampled
/// Android `AHardwareBuffer` frames in `buffers`.
pub(crate) fn prepare_direct_submit<'a>(
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    buffers: impl IntoIterator<Item = &'a HardwareBuffer>,
) -> (Option<DirectBarriers>, Option<acquire::WaitSemGuard>) {
    let mut images: Vec<rune_gpu::vk::Image> = Vec::new();
    let mut wait_sems: Vec<rune_gpu::vk::Semaphore> = Vec::new();
    let mut barrier_params: Option<(abi::ExternalQueueFamily, u32)> = None;

    for hb in buffers {
        let mut guard = crate::native_surface::lock::lock(&hb.state.direct);
        let Some(ds) = guard.as_mut() else {
            continue;
        };
        if ds.device != *device {
            continue;
        }
        barrier_params.get_or_insert((ds.external_queue_family, ds.queue_family_index));
        if !images.contains(&ds.raw_image) {
            images.push(ds.raw_image);
        }
        if let Some(sem) = ds.wait_sem.take() {
            wait_sems.push(sem);
        }
    }
    let Some((external, qfi)) = barrier_params else {
        return (None, None);
    };
    let acquire = vulkan::encode_barrier_cb(
        device,
        abi::TransferPhase::Acquire,
        abi::ReadTarget::DirectSample,
        external,
        qfi,
        &images,
    );
    let release = vulkan::encode_barrier_cb(
        device,
        abi::TransferPhase::Release,
        abi::ReadTarget::DirectSample,
        external,
        qfi,
        &images,
    );
    acquire::stage_wait_semaphores(queue, &wait_sems);
    let sem_guard =
        (!wait_sems.is_empty()).then(|| acquire::WaitSemGuard::new(device.clone(), wait_sems));
    (Some(DirectBarriers { acquire, release }), sem_guard)
}

/// Submits `encoder` on `queue`, bracketing it with `barriers` when direct-sampled Android
/// `AHardwareBuffer`s were sampled by `encoder`.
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