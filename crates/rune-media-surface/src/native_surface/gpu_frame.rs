//! Cross-platform wrapper for frames produced by another GPU process or API.
//!
//! [`GpuFrame`] unifies `macos::PixelBuffer` (`IOSurface` / `CVPixelBuffer`), `linux::Dmabuf`
//! (Vulkan import with explicit DRM format modifiers), and `windows::SharedTexture` (named
//! D3D11/D3D12 shared textures) behind one value type and one pair of push methods on
//! [`NativeSurface`] ([`NativeSurface::push_gpu_frame`] and
//! [`NativeSurface::push_gpu_frame_oriented`]). Existing platform-specific `push*` methods remain
//! available for backwards compatibility.

mod handle;
mod import;

use super::*;

/// Compile-time capabilities and synchronization contract for [`GpuFrame`] on a target OS.
///
/// Query the active target's contract with [`GpuFrame::contract`] (or
/// [`NativeSurface::gpu_frame_contract`]) so cross-platform callers do not need `#[cfg]` ladders
/// to size producer pools or inspect copy/release semantics.
///
/// | Target | Backing handle | Copies | `on_release` callback | GPU release fence | Producer acquire fence | Formats |
/// |---|---|---|---|---|---|---|
/// | macOS / iOS | `macos::PixelBuffer` (`IOSurface` / `CVPixelBuffer`) | None (sampled in place) | Fires once after GPU release, drop, error, `clear`, or skip | None | `MTLSharedEvent` + value (`ProducerFence::from_metal_shared_event`, `PixelBuffer::ready_after`) | BGRA, RGBA16F, NV12, P010 |
/// | Linux | `linux::Dmabuf` (Vulkan explicit DRM modifier) | None (direct-sampled in place, cached by `DmabufBuffer` identity) for single-plane RGB/f16 and packed 4:4:4 formats (`ARGB8888`, `ABGR8888`, `XRGB8888`, `XBGR8888`, `ABGR2101010`, `XBGR2101010`, `ABGR16161616F`, `XBGR16161616F`, `XYUV8888`, `XVYU2101010`) and biplanar `NV12`/`P010` (per-plane `MUTABLE_FORMAT` views when `samplerYcbcrConversion` and `VkImageFormatListCreateInfo` are supported) whose explicit modifier supports linear-filterable `SAMPLED_IMAGE`; 1 GPU copy into 3-slot pool for `ARGB2101010`/`XRGB2101010`, `TRANSFER_SRC`-only or non-`MUTABLE_FORMAT` modifiers, and `Dmabuf::prefer_copy(true)` when `TRANSFER_SRC` is importable | Fires once: for direct-sampled frames only after the frame is retired (replaced, cleared, or dropped) and GPU sampling completes; for copy-fallback frames once the GPU copy completes; also on error, drop, `clear`, or skip (keep 2–3 buffers when recycling via `on_release`, or pass `Dmabuf::prefer_copy(true)`) | None | `sync_file` fd (`ProducerFence::from_sync_file`, `Dmabuf::acquire_fence`; GPU wait with `VK_KHR_external_semaphore_fd`, off-thread `poll` fallback) | ARGB8888, ABGR8888, XRGB8888, XBGR8888, ARGB2101010, XRGB2101010, ABGR2101010, XBGR2101010, ABGR16161616F, XBGR16161616F, NV12, P010, XYUV8888, XVYU2101010 |
/// | Windows | `windows::SharedTexture` (named, unnamed NT `OwnedHandle`, `ID3D11Texture2D`, `ID3D12Resource`, or `D3d11FrameBridge`) | Default: 1 GPU copy into 3-slot pool; opt-in `SharedTexture::direct_sample(true)`: none (sampled in place) for eligible single-slice `BGRA8`, `RGBA16F`, `NV12`, and `P010` textures, with transparent copy fallback otherwise | Fires once: after copy completes on the copy path, or after retire + last GPU sampling completes when direct-sampled; also on error, drop, `clear`, or skip | Named `ID3D12Fence` via `windows::SharedTexture::release_fence` (after copy, or after retire + last GPU sampling when direct-sampled) | Named or NT-handle `ID3D12Fence` + value (`ProducerFence::from_d3d12_*`, `SharedTexture::acquire_fence`) | BGRA8, RGBA16F, NV12, P010, AYUV, Y410 (including array slices) |
/// | Android | `android::HardwareBuffer` (`AHardwareBuffer` via `VK_ANDROID_external_memory_android_hardware_buffer`) | None (direct-sampled in place, cached by AHB identity) for linear-filterable `SAMPLED_IMAGE` RGB formats including `RGBX8`, and for YCbCr / `VkExternalFormatANDROID` formats drawn by ungraded `SurfaceRenderer` via an immutable `VkSamplerYcbcrConversion` sampler (when `samplerYcbcrConversion` is enabled and neither `ImportCapabilities::prefer_copy` nor `HardwareBuffer::prefer_copy` is set); 1 GPU copy or cached-source `VkSamplerYcbcrConversion` blit into 3-slot pool for `TRANSFER_SRC`-only RGB, PowerVR / `RUNE_AHB_FORCE_COPY`, `prefer_copy(true)`, standalone `SurfaceImporter::import` / `ExternalSurface`, active grading, or unsupported formats | Fires once after `AHardwareBuffer_release`: for direct-sampled frames only after the frame is retired (replaced, cleared, or dropped) and GPU sampling completes; for copy/blit-fallback frames once the GPU copy/blit completes; also on error, drop, `clear`, or skip (keep 2–3+ buffers when recycling via `on_release`) | None | `sync_file` fd (`ProducerFence::from_sync_file`, `HardwareBuffer::acquire_fence`; GPU wait with `VK_KHR_external_semaphore_fd`, off-thread `poll` fallback) | RGBA8, RGBX8, RGBA16F, R10G10B10A2, Y8Cb8Cr8_420, P010, and vendor external MediaCodec YUV (protected content rejected) |
/// | Web (`wasm32-unknown-unknown` + `web-video`) | `web::WebExternalImage` (`VideoFrame`, `ImageBitmap`, `HTMLCanvasElement`, `OffscreenCanvas`, `HTMLVideoElement`) | 1 GPU copy via `Queue::copy_external_image_to_texture` (zero WASM linear-memory copy; WebGL2 stages `VideoFrame`/`OffscreenCanvas` and flipped/premultiplied `ImageBitmap` through a reusable 2D canvas) | Fires once after `VideoFrame::close()` / JS handle drop, error, `clear`, or skip | None | None | RGBA8 (browser-managed color conversion) |
/// | Other (WASI, `wasm32` without `web-video`, …) | Unsupported (`GpuFrameHandle` is uninhabited) | — | — | — | — | Use [`ByteFrame`] |
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct GpuFrameContract {
    /// Whether this target supports importing external GPU frames via [`GpuFrame`].
    pub supported: bool,
    /// Whether Rune always samples the producer's backing surface in place without an intermediate
    /// copy. Targets that direct-sample only a subset of formats or modifiers (such as
    /// [`Self::LINUX`] and [`Self::ANDROID`]) report `false`; check the table above before
    /// assuming a frame is copied immediately on import.
    pub zero_copy: bool,
    /// Whether [`GpuFrame::on_release`] is guaranteed to run once even if a frame is dropped,
    /// fails validation, is cleared, or is superseded before draw.
    pub release_callback_on_skip: bool,
    /// Whether the platform handle also supports signaling a GPU release fence after copy.
    pub gpu_release_fence: bool,
    /// Whether quarter-turn rotation/flip ([`Orient`]) is applied while sampling.
    pub oriented: bool,
    /// Whether a GPU-side producer acquire fence can be attached to wait before sampling.
    pub producer_acquire_fence: bool,
}

impl GpuFrameContract {
    /// Contract for macOS (`IOSurface` / `CVPixelBuffer` zero-copy import).
    pub const MACOS: Self = Self {
        supported: true,
        zero_copy: true,
        release_callback_on_skip: true,
        gpu_release_fence: false,
        oriented: true,
        producer_acquire_fence: true,
    };

    /// Contract for iOS (`IOSurface` / `CVPixelBuffer` zero-copy import via Metal).
    pub const IOS: Self = Self::MACOS;

    /// Contract for Linux (Vulkan `dmabuf` import with explicit DRM format modifiers).
    ///
    /// `zero_copy` stays `false` (matching [`Self::ANDROID`]) because `ARGB2101010`/`XRGB2101010`,
    /// `TRANSFER_SRC`-only modifiers, `NV12`/`P010` modifiers or drivers without `MUTABLE_FORMAT`
    /// per-plane direct-sample support, and `Dmabuf::prefer_copy(true)` frames still copy into a
    /// 3-slot pool. Single-plane RGB/f16, packed 4:4:4 (`XYUV8888`/`XVYU2101010`), and supported
    /// biplanar `NV12`/`P010` frames whose explicit modifier supports linear-filterable
    /// `SAMPLED_IMAGE` are direct-sampled in place and stay retained until replaced, cleared, or
    /// dropped and GPU sampling completes.
    pub const LINUX: Self = Self {
        supported: true,
        zero_copy: false,
        release_callback_on_skip: true,
        gpu_release_fence: false,
        oriented: true,
        producer_acquire_fence: true,
    };

    /// Contract for Windows (D3D11/D3D12 shared texture import).
    ///
    /// `zero_copy` stays `false` because the default path copies into a 3-slot pool and opt-in
    /// `windows::SharedTexture::direct_sample(true)` falls back to copying for ineligible
    /// resources (such as multi-slice arrays, `DENY_SHADER_RESOURCE`, cross-adapter textures, and
    /// `AYUV`/`Y410`).
    pub const WINDOWS: Self = Self {
        supported: true,
        zero_copy: false,
        release_callback_on_skip: true,
        gpu_release_fence: true,
        oriented: true,
        producer_acquire_fence: true,
    };

    /// Contract for Android (Vulkan `VK_ANDROID_external_memory_android_hardware_buffer` import).
    ///
    /// `zero_copy` stays `false` because `TRANSFER_SRC`-only RGB, PowerVR / `RUNE_AHB_FORCE_COPY`,
    /// `HardwareBuffer::prefer_copy(true)`, standalone `SurfaceImporter::import` / `ExternalSurface`,
    /// and active color-grading draws fall back to a 3-slot pooled copy or `VkSamplerYcbcrConversion`
    /// blit. Direct-sampled RGB and YCbCr/external frames stay retained until replaced, cleared, or
    /// dropped and GPU sampling completes.
    pub const ANDROID: Self = Self {
        supported: true,
        zero_copy: false,
        release_callback_on_skip: true,
        gpu_release_fence: false,
        oriented: true,
        producer_acquire_fence: true,
    };

    /// Contract for browser `wasm32` with `web-video` enabled (`VideoFrame`, `ImageBitmap`,
    /// `HTMLCanvasElement`, `OffscreenCanvas`, `HTMLVideoElement` via
    /// `Queue::copy_external_image_to_texture`).
    pub const WEB: Self = Self {
        supported: true,
        zero_copy: false,
        release_callback_on_skip: true,
        gpu_release_fence: false,
        oriented: true,
        producer_acquire_fence: false,
    };

    /// Contract for targets without external GPU frame import (WASI, `wasm32` without `web-video`, …).
    pub const UNSUPPORTED: Self = Self {
        supported: false,
        zero_copy: false,
        release_callback_on_skip: false,
        gpu_release_fence: false,
        oriented: false,
        producer_acquire_fence: false,
    };

    /// Returns the compile-time contract for the active build target.
    pub const fn current() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::MACOS
        }
        #[cfg(target_os = "ios")]
        {
            Self::IOS
        }
        #[cfg(target_os = "linux")]
        {
            Self::LINUX
        }
        #[cfg(target_os = "windows")]
        {
            Self::WINDOWS
        }
        #[cfg(target_os = "android")]
        {
            Self::ANDROID
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
        {
            Self::WEB
        }
        #[cfg(not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "linux",
            target_os = "windows",
            target_os = "android",
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")
        )))]
        {
            Self::UNSUPPORTED
        }
    }
}

/// Platform-native GPU frame handle wrapped inside a [`GpuFrame`].
///
/// Only the variant for the active target OS is compiled (`PixelBuffer` on macOS, `Dmabuf` on
/// Linux, `SharedTexture` on Windows). On targets without external GPU frame import (`ios`,
/// `android`, `wasm32`, …), the enum is uninhabited (`Option<GpuFrame>` is zero-sized) while
/// keeping cross-platform function signatures identical everywhere.
#[non_exhaustive]
pub enum GpuFrameHandle {
    /// Retained CoreVideo `CVPixelBuffer` (including zero-copy `IOSurface` wrappers) on macOS.
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    PixelBuffer(macos::PixelBuffer),
    /// Finished frame in a Vulkan-imported Linux dmabuf with explicit DRM format modifier.
    #[cfg(target_os = "linux")]
    Dmabuf(linux::Dmabuf),
    /// Named D3D11/D3D12 shared BGRA8 texture on Windows.
    #[cfg(target_os = "windows")]
    SharedTexture(windows::SharedTexture),
    /// Retained Android `AHardwareBuffer` imported via Vulkan external memory.
    #[cfg(target_os = "android")]
    HardwareBuffer(android::HardwareBuffer),
    /// Browser external image (`VideoFrame`, `ImageBitmap`, `HTMLCanvasElement`,
    /// `OffscreenCanvas`, or `HTMLVideoElement`) uploaded via `copyExternalImageToTexture`.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
    WebExternalImage(web::WebExternalImage),
}

/// One completed frame from an external GPU producer (an `IOSurface` / `CVPixelBuffer` on macOS,
/// a Vulkan `dmabuf` on Linux, or a named D3D11/D3D12 shared texture on Windows), delivered to
/// [`NativeSurface::push_gpu_frame`] or [`NativeSurface::push_gpu_frame_oriented`] through one
/// cross-platform API.
///
/// Construct a `GpuFrame` at the platform boundary via [`From`] or the OS-gated constructors
/// (`from_iosurface`, `from_pixel_buffer`, `from_dmabuf`, `from_shared_texture`), then pass it
/// through shared cross-platform code using [`with_orient`](Self::with_orient),
/// [`with_color`](Self::with_color), [`with_hdr_peak_nits`](Self::with_hdr_peak_nits), and
/// [`on_release`](Self::on_release) without `#[cfg]` branches.
///
/// IPC handle transport (Mach ports, `SCM_RIGHTS`, duplicated NT handles) stays in the caller.
/// Producer writes must finish before pushing unless a [`ProducerFence`] is attached via
/// [`with_producer_fence`](Self::with_producer_fence) (or on the underlying platform handle). See
/// [`GpuFrameContract`] for the per-platform copy, release, and fence table.
pub struct GpuFrame {
    // Field order matters: `handle` and `fence` drop before `release` so if a `GpuFrame` is
    // dropped without being pushed, OS handles release strictly before notifying the producer.
    handle: GpuFrameHandle,
    fence: Option<ProducerFence>,
    orient: Orient,
    color: Option<ColorInfo>,
    hdr_peak_nits: Option<f32>,
    release: Option<Arc<release::ReleaseGuard>>,
}

impl std::fmt::Debug for GpuFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GpuFrame")
            .field("handle", &self.handle)
            .field("fence", &self.fence)
            .field("orient", &self.orient)
            .field("color", &self.color)
            .field("hdr_peak_nits", &self.hdr_peak_nits)
            .field("has_release", &self.release.is_some())
            .finish()
    }
}

impl GpuFrame {
    /// Returns the compile-time [`GpuFrameContract`] for the active build target.
    pub const fn contract() -> GpuFrameContract {
        GpuFrameContract::current()
    }

    /// Wraps a platform-native [`GpuFrameHandle`] with upright orientation ([`Orient::UP`]) and
    /// default color metadata from the handle.
    pub fn new(handle: GpuFrameHandle) -> Self {
        Self { handle, fence: None, orient: Orient::UP, color: None, hdr_peak_nits: None, release: None }
    }

    /// Wraps a retained macOS or iOS `CVPixelBuffer` (or `IOSurface`-backed `macos::PixelBuffer`).
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub fn from_pixel_buffer(buffer: macos::PixelBuffer) -> Self {
        Self::new(GpuFrameHandle::PixelBuffer(buffer))
    }

    /// Safe zero-copy constructor from an IOSurface-backed `CFRetained<CVPixelBuffer>` on macOS or iOS.
    /// See [`macos::PixelBuffer::new`].
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub fn from_cv_pixel_buffer(
        buffer: macos::CFRetained<macos::CVPixelBuffer>,
    ) -> Result<Self, String> {
        macos::PixelBuffer::new(buffer).map(Self::from_pixel_buffer)
    }

    /// Safe zero-copy constructor from a typed macOS or iOS [`macos::IOSurfaceRef`] tagged with `color`.
    /// See [`macos::PixelBuffer::from_io_surface`].
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub fn from_io_surface(
        surface: &macos::IOSurfaceRef,
        color: ColorInfo,
    ) -> Result<Self, String> {
        macos::PixelBuffer::from_io_surface(surface, color).map(Self::from_pixel_buffer)
    }

    /// Wraps a macOS `IOSurfaceRef` without copying, tagging it with `color`.
    ///
    /// # Safety
    /// `raw` must be a live `IOSurfaceRef` containing complete BGRA, `64RGBAHalf`, `420v`,
    /// `420f`, `x420`, or `xf20` pixels. It must remain immutable through all GPU uses (until
    /// [`Self::on_release`] fires), including through aliases in other processes.
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    #[allow(unsafe_code)]
    pub unsafe fn from_iosurface(
        raw: *mut std::ffi::c_void,
        color: ColorInfo,
    ) -> Result<Self, String> {
        // SAFETY: caller upholds `macos::PixelBuffer::from_iosurface`'s liveness and immutability
        // preconditions for `raw`.
        unsafe { macos::PixelBuffer::from_iosurface(raw, color) }.map(Self::from_pixel_buffer)
    }

    /// Wraps a Linux Vulkan `dmabuf` frame (`linux::Dmabuf`).
    #[cfg(target_os = "linux")]
    pub fn from_dmabuf(frame: linux::Dmabuf) -> Self {
        Self::new(GpuFrameHandle::Dmabuf(frame))
    }

    /// Wraps an Android `AHardwareBuffer` frame (`android::HardwareBuffer`).
    #[cfg(target_os = "android")]
    pub fn from_hardware_buffer(buffer: android::HardwareBuffer) -> Self {
        Self::new(GpuFrameHandle::HardwareBuffer(buffer))
    }

    /// Retains a borrowed Android `AHardwareBuffer*` via `AHardwareBuffer_acquire` and wraps it
    /// in a [`GpuFrame`]. See [`android::HardwareBuffer::from_raw`].
    ///
    /// # Safety
    /// When non-null, `raw` must be a live `AHardwareBuffer*` valid for `AHardwareBuffer_acquire`
    /// and `AHardwareBuffer_describe`. Its contents must remain unmodified until
    /// [`Self::on_release`] fires (after any attached [`ProducerFence`] signals).
    #[cfg(target_os = "android")]
    #[allow(unsafe_code)]
    pub unsafe fn from_ahardware_buffer(raw: *mut std::ffi::c_void) -> Result<Self, String> {
        // SAFETY: caller upholds `android::HardwareBuffer::from_raw`'s liveness preconditions.
        unsafe { android::HardwareBuffer::from_raw(raw) }.map(Self::from_hardware_buffer)
    }

    /// Wraps a Windows D3D11/D3D12 shared texture (`windows::SharedTexture`).
    #[cfg(target_os = "windows")]
    pub fn from_shared_texture(texture: windows::SharedTexture) -> Self {
        Self::new(GpuFrameHandle::SharedTexture(texture))
    }

    /// Safe constructor from an unnamed Windows NT shared texture handle
    /// (`BGRA8`, `RGBA16F`, `NV12`, or `P010`). See [`windows::SharedTexture::from_nt_handle`].
    #[cfg(target_os = "windows")]
    pub fn from_nt_handle(
        handle: std::os::windows::io::OwnedHandle,
        width: u32,
        height: u32,
        format: Format,
    ) -> Result<Self, String> {
        windows::SharedTexture::from_nt_handle(handle, width, height, format)
            .map(Self::from_shared_texture)
    }

    /// Safe zero-copy constructor from a shared Windows `ID3D11Texture2D`
    /// (`D3D11_RESOURCE_MISC_SHARED_NTHANDLE`, `BGRA8`/`RGBA16F`/`NV12`/`P010`).
    /// See [`windows::SharedTexture::from_d3d11_texture`].
    #[cfg(target_os = "windows")]
    pub fn from_d3d11_texture(
        texture: &windows::ID3D11Texture2D,
        array_slice: u32,
    ) -> Result<Self, String> {
        windows::SharedTexture::from_d3d11_texture(texture, array_slice)
            .map(Self::from_shared_texture)
    }

    /// Safe zero-copy constructor from a shared Windows `ID3D12Resource`
    /// (`D3D12_HEAP_FLAG_SHARED`, `BGRA8`/`RGBA16F`/`NV12`/`P010`).
    /// See [`windows::SharedTexture::from_d3d12_resource`].
    #[cfg(target_os = "windows")]
    pub fn from_d3d12_resource(
        resource: &windows::ID3D12Resource,
        array_slice: u32,
    ) -> Result<Self, String> {
        windows::SharedTexture::from_d3d12_resource(resource, array_slice)
            .map(Self::from_shared_texture)
    }

    /// Wraps a browser [`web::WebExternalImage`] (`VideoFrame`, `ImageBitmap`,
    /// `HTMLCanvasElement`, `OffscreenCanvas`, or `HTMLVideoElement`) on `wasm32`.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
    pub fn from_web_external_image(image: web::WebExternalImage) -> Self {
        Self::new(GpuFrameHandle::WebExternalImage(image))
    }

    /// Wraps a WebCodecs `VideoFrame` with automatic `close()` on drop and safe dimension
    /// validation (`1..=8192`).
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
    pub fn from_web_video_frame(frame: web_sys::VideoFrame) -> Result<Self, String> {
        web::WebExternalImage::from_video_frame(frame).map(Self::from_web_external_image)
    }

    /// Wraps a browser `ImageBitmap` with safe dimension validation (`1..=8192`).
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
    pub fn from_web_image_bitmap(bitmap: web_sys::ImageBitmap) -> Result<Self, String> {
        web::WebExternalImage::from_image_bitmap(bitmap).map(Self::from_web_external_image)
    }

    /// Wraps an on-screen `HTMLCanvasElement` with safe dimension validation (`1..=8192`).
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
    pub fn from_web_html_canvas(canvas: web_sys::HtmlCanvasElement) -> Result<Self, String> {
        web::WebExternalImage::from_html_canvas(canvas).map(Self::from_web_external_image)
    }

    /// Wraps an `OffscreenCanvas` with safe dimension validation (`1..=8192`).
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
    pub fn from_web_offscreen_canvas(canvas: web_sys::OffscreenCanvas) -> Result<Self, String> {
        web::WebExternalImage::from_offscreen_canvas(canvas).map(Self::from_web_external_image)
    }

    /// Wraps a decoded `HTMLVideoElement` with safe dimension validation (`1..=8192`).
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
    pub fn from_web_html_video(video: web_sys::HtmlVideoElement) -> Result<Self, String> {
        web::WebExternalImage::from_html_video(video).map(Self::from_web_external_image)
    }

    /// Classifies a JS `Object` (`VideoFrame`, `ImageBitmap`, `HTMLCanvasElement`,
    /// `OffscreenCanvas`, or `HTMLVideoElement`) with safe dimension validation (`1..=8192`).
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
    pub fn from_web_js_object(object: js_sys::Object) -> Result<Self, String> {
        web::WebExternalImage::from_js_object(object).map(Self::from_web_external_image)
    }

    /// Sets the quarter-turn rotation and/or flip applied while sampling. Validated when pushed;
    /// see [`Orient`].
    pub fn with_orient(mut self, orient: Orient) -> Self {
        self.orient = orient;
        self
    }

    /// Orientation configured on this frame ([`Orient::UP`] by default).
    pub const fn orient(&self) -> Orient {
        self.orient
    }

    /// Overrides the frame's [`ColorInfo`] (matrix, transfer, gamut) when pushed. When unset,
    /// the handle's own metadata is used (CoreVideo attachments on macOS, `Dmabuf::with_color` on
    /// Linux, `ColorInfo::default()` on Windows).
    pub fn with_color(mut self, color: ColorInfo) -> Self {
        self.color = Some(color);
        self
    }

    /// Explicit [`ColorInfo`] override set via [`Self::with_color`], if any.
    pub const fn color(&self) -> Option<ColorInfo> {
        self.color
    }

    /// Attaches an explicit HDR content peak luminance in `cd/m²` (nits) for BT.2390 tone mapping
    /// when the effective transfer function is [`Transfer::Pq`] or [`Transfer::Hlg`]. Non-finite
    /// or non-positive values fall back to [`DEFAULT_HDR_PEAK_NITS`], and out-of-range values are
    /// clamped to `[SDR_REFERENCE_WHITE_NITS, PQ_PEAK_NITS]`.
    pub fn with_hdr_peak_nits(mut self, peak_nits: f32) -> Self {
        self.hdr_peak_nits = Some(hdr::sanitize_peak_nits(peak_nits));
        self
    }

    /// Explicit sanitized HDR peak luminance override set via [`Self::with_hdr_peak_nits`], if any.
    pub const fn hdr_peak_nits(&self) -> Option<f32> {
        self.hdr_peak_nits
    }

    /// Runs `f` once when Rune is done reading the producer's surface — including immediately on
    /// drop, push validation failure, import error, [`NativeSurface::clear`], or superseding push
    /// before the frame is ever drawn — so fixed-size producer surface pools can recycle skipped
    /// and drawn slots with one code path on macOS, Linux, and Windows.
    ///
    /// Chaining `.on_release(a).on_release(b)` on a `GpuFrame` disarms `a` without running it and
    /// installs `b`. When pushed (or extracted via [`Self::into_handle`]), this callback replaces
    /// any callback previously attached directly to the underlying handle (`PixelBuffer::on_release`,
    /// `Dmabuf::on_read`, or `SharedTexture::on_release`). On Windows, `on_release` composes cleanly
    /// with `SharedTexture::release_fence`.
    ///
    /// `f` may run synchronously on the caller's thread or on Rune's GPU completion thread, is
    /// never invoked while holding [`NativeSurface`]'s internal lock, and any panic inside `f` is
    /// caught so it cannot unwind across a GPU completion callback or destructor.
    /// Attaches a [`ProducerFence`] that must signal before Rune samples or copies this frame,
    /// so the producer does not need to block on the CPU before handing the frame over.
    ///
    /// Replaces any fence previously set via this method. When pushed (or extracted via
    /// [`Self::into_handle`]), this fence also replaces any fence previously attached directly on
    /// the wrapped platform handle.
    pub fn with_producer_fence(mut self, fence: ProducerFence) -> Self {
        self.fence = Some(fence);
        self
    }

    /// Producer acquire fence attached via [`Self::with_producer_fence`], if any.
    pub const fn producer_fence(&self) -> Option<&ProducerFence> {
        self.fence.as_ref()
    }

    pub fn on_release(mut self, f: impl FnOnce() + Send + 'static) -> Self {
        release::replace(&mut self.release, f);
        self
    }
}

#[cfg(any(target_os = "macos", target_os = "ios", target_os = "linux", target_os = "windows", target_os = "android", all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"), test))]
pub(super) fn resolve_hdr_peak_nits(
    transfer: Transfer,
    override_nits: Option<f32>,
    fallback: impl FnOnce() -> Option<f32>,
) -> Option<f32> {
    matches!(transfer, Transfer::Pq | Transfer::Hlg)
        .then(|| override_nits.or_else(fallback))
        .flatten()
}

pub(super) fn validate_gpu_size(size: [u32; 2]) -> Result<(), String> {
    if size.contains(&0) || size.iter().any(|v| *v > 16384) {
        return Err("video size must be 1..16384".into());
    }
    Ok(())
}

pub(super) fn validate_biplanar_size(format: Format, size: [u32; 2]) -> Result<(), String> {
    if format.biplanar_bpc().is_some() && (!size[0].is_multiple_of(2) || !size[1].is_multiple_of(2))
    {
        return Err("NV12/P010 requires even dimensions".into());
    }
    Ok(())
}

impl NativeSurface {
    /// Returns the compile-time [`GpuFrameContract`] describing how [`Self::push_gpu_frame`]
    /// imports and releases frames on the active target OS.
    pub const fn gpu_frame_contract() -> GpuFrameContract {
        GpuFrameContract::current()
    }
}
