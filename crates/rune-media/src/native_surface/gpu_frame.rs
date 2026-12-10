//! Cross-platform wrapper for frames produced by another GPU process or API.
//!
//! [`GpuFrame`] unifies `macos::PixelBuffer` (`IOSurface` / `CVPixelBuffer`), `linux::Dmabuf`
//! (Vulkan import with explicit DRM format modifiers), and `windows::SharedTexture` (named
//! D3D11/D3D12 shared textures) behind one value type and one pair of push methods on
//! [`NativeSurface`] ([`NativeSurface::push_gpu_frame`] and
//! [`NativeSurface::push_gpu_frame_oriented`]). Existing platform-specific `push*` methods remain
//! available for backwards compatibility.

use super::*;

/// Compile-time capabilities and synchronization contract for [`GpuFrame`] on a target OS.
///
/// Query the active target's contract with [`GpuFrame::contract`] (or
/// [`NativeSurface::gpu_frame_contract`]) so cross-platform callers do not need `#[cfg]` ladders
/// to size producer pools or inspect copy/release semantics.
///
/// | Target | Backing handle | Copies | `on_release` callback | GPU release fence | Producer acquire fence | Formats |
/// |---|---|---|---|---|---|---|
/// | macOS | `macos::PixelBuffer` (`IOSurface` / `CVPixelBuffer`) | None (sampled in place) | Fires once after GPU release, drop, error, `clear`, or skip | None | `MTLSharedEvent` + value (`ProducerFence::from_metal_shared_event`, `PixelBuffer::ready_after`) | BGRA, RGBA16F, NV12, P010 |
/// | Linux | `linux::Dmabuf` (Vulkan explicit DRM modifier) | 1 GPU copy into 3-slot pool | Fires once after copy completes, error, drop, `clear`, or skip | None | `sync_file` fd (`ProducerFence::from_sync_file`, `Dmabuf::acquire_fence`; GPU wait with `VK_KHR_external_semaphore_fd`, off-thread `poll` fallback) | ARGB8888, ABGR8888, XRGB8888, XBGR8888, ARGB2101010, XRGB2101010, ABGR2101010, XBGR2101010, ABGR16161616F, XBGR16161616F, NV12, P010 |
/// | Windows | `windows::SharedTexture` (named, unnamed NT `OwnedHandle`, `ID3D11Texture2D`, `ID3D12Resource`, or `D3d11FrameBridge`) | 1 GPU copy into 3-slot pool | Fires once after copy completes, error, drop, `clear`, or skip | Named `ID3D12Fence` via `windows::SharedTexture::release_fence` (drawn frames only) | Named or NT-handle `ID3D12Fence` + value (`ProducerFence::from_d3d12_*`, `SharedTexture::acquire_fence`) | BGRA8, RGBA16F, NV12, P010 (including array slices) |
/// | Android | `android::HardwareBuffer` (`AHardwareBuffer` via `VK_ANDROID_external_memory_android_hardware_buffer`) | None (direct-sampled in place, cached by AHB identity) for linear-filterable `SAMPLED_IMAGE` RGB formats including `RGBX8`; 1 GPU copy or cached-source `VkSamplerYcbcrConversion` blit into 3-slot pool for `TRANSFER_SRC`-only / YCbCr / vendor external formats | Fires once after sampling or copy/blit completes and `AHardwareBuffer_release`, error, drop, `clear`, or skip | None | `sync_file` fd (`ProducerFence::from_sync_file`, `HardwareBuffer::acquire_fence`; GPU wait with `VK_KHR_external_semaphore_fd`, off-thread `poll` fallback) | RGBA8, RGBX8, RGBA16F, R10G10B10A2, Y8Cb8Cr8_420, P010, and vendor external MediaCodec YUV |
/// | Other (`ios`, `wasm32`, …) | Unsupported (`GpuFrameHandle` is uninhabited) | — | — | — | — | Use [`ByteFrame`] |
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct GpuFrameContract {
    /// Whether this target supports importing external GPU frames via [`GpuFrame`].
    pub supported: bool,
    /// Whether Rune samples the producer's backing surface in place without an intermediate copy.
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

    /// Contract for Linux (Vulkan `dmabuf` import with explicit DRM format modifiers).
    pub const LINUX: Self = Self {
        supported: true,
        zero_copy: false,
        release_callback_on_skip: true,
        gpu_release_fence: false,
        oriented: true,
        producer_acquire_fence: true,
    };

    /// Contract for Windows (named D3D11/D3D12 shared BGRA8 texture import).
    pub const WINDOWS: Self = Self {
        supported: true,
        zero_copy: false,
        release_callback_on_skip: true,
        gpu_release_fence: true,
        oriented: true,
        producer_acquire_fence: true,
    };

    /// Contract for Android (Vulkan `VK_ANDROID_external_memory_android_hardware_buffer` import).
    pub const ANDROID: Self = Self {
        supported: true,
        zero_copy: false,
        release_callback_on_skip: true,
        gpu_release_fence: false,
        oriented: true,
        producer_acquire_fence: true,
    };

    /// Contract for targets without external GPU frame import (`ios`, `wasm32`, …).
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
        #[cfg(not(any(
            target_os = "macos",
            target_os = "linux",
            target_os = "windows",
            target_os = "android"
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
    #[cfg(target_os = "macos")]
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
}

impl std::fmt::Debug for GpuFrameHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        #[cfg(not(any(
            target_os = "macos",
            target_os = "linux",
            target_os = "windows",
            target_os = "android"
        )))]
        {
            let _ = f;
            match *self {}
        }
        #[cfg(any(
            target_os = "macos",
            target_os = "linux",
            target_os = "windows",
            target_os = "android"
        ))]
        match self {
            #[cfg(target_os = "macos")]
            Self::PixelBuffer(_) => f.write_str("PixelBuffer(..)"),
            #[cfg(target_os = "linux")]
            Self::Dmabuf(dmabuf) => f.debug_tuple("Dmabuf").field(dmabuf).finish(),
            #[cfg(target_os = "windows")]
            Self::SharedTexture(shared) => f.debug_tuple("SharedTexture").field(shared).finish(),
            #[cfg(target_os = "android")]
            Self::HardwareBuffer(ahb) => f.debug_tuple("HardwareBuffer").field(ahb).finish(),
        }
    }
}

#[cfg(target_os = "macos")]
impl From<macos::PixelBuffer> for GpuFrameHandle {
    fn from(buffer: macos::PixelBuffer) -> Self {
        Self::PixelBuffer(buffer)
    }
}

#[cfg(target_os = "linux")]
impl From<linux::Dmabuf> for GpuFrameHandle {
    fn from(dmabuf: linux::Dmabuf) -> Self {
        Self::Dmabuf(dmabuf)
    }
}

#[cfg(target_os = "windows")]
impl From<windows::SharedTexture> for GpuFrameHandle {
    fn from(texture: windows::SharedTexture) -> Self {
        Self::SharedTexture(texture)
    }
}

#[cfg(target_os = "android")]
impl From<android::HardwareBuffer> for GpuFrameHandle {
    fn from(buffer: android::HardwareBuffer) -> Self {
        Self::HardwareBuffer(buffer)
    }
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

impl From<GpuFrameHandle> for GpuFrame {
    fn from(handle: GpuFrameHandle) -> Self {
        Self::new(handle)
    }
}

#[cfg(target_os = "macos")]
impl From<macos::PixelBuffer> for GpuFrame {
    fn from(buffer: macos::PixelBuffer) -> Self {
        Self::from_pixel_buffer(buffer)
    }
}

#[cfg(target_os = "linux")]
impl From<linux::Dmabuf> for GpuFrame {
    fn from(dmabuf: linux::Dmabuf) -> Self {
        Self::from_dmabuf(dmabuf)
    }
}

#[cfg(target_os = "windows")]
impl From<windows::SharedTexture> for GpuFrame {
    fn from(texture: windows::SharedTexture) -> Self {
        Self::from_shared_texture(texture)
    }
}

#[cfg(target_os = "android")]
impl From<android::HardwareBuffer> for GpuFrame {
    fn from(buffer: android::HardwareBuffer) -> Self {
        Self::from_hardware_buffer(buffer)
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

    /// Wraps a retained macOS `CVPixelBuffer` (or `IOSurface`-backed `macos::PixelBuffer`).
    #[cfg(target_os = "macos")]
    pub fn from_pixel_buffer(buffer: macos::PixelBuffer) -> Self {
        Self::new(GpuFrameHandle::PixelBuffer(buffer))
    }

    /// Safe zero-copy constructor from an IOSurface-backed `CFRetained<CVPixelBuffer>` on macOS.
    /// See [`macos::PixelBuffer::new`].
    #[cfg(target_os = "macos")]
    pub fn from_cv_pixel_buffer(
        buffer: macos::CFRetained<macos::CVPixelBuffer>,
    ) -> Result<Self, String> {
        macos::PixelBuffer::new(buffer).map(Self::from_pixel_buffer)
    }

    /// Safe zero-copy constructor from a typed macOS [`macos::IOSurfaceRef`] tagged with `color`.
    /// See [`macos::PixelBuffer::from_io_surface`].
    #[cfg(target_os = "macos")]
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
    #[cfg(target_os = "macos")]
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

    /// True if a producer acquire fence is attached either via [`Self::with_producer_fence`] or
    /// directly on the wrapped platform handle.
    pub fn has_producer_fence(&self) -> bool {
        if self.fence.is_some() {
            return true;
        }
        #[cfg(not(any(
            target_os = "macos",
            target_os = "linux",
            target_os = "windows",
            target_os = "android"
        )))]
        match self.handle {}
        #[cfg(any(
            target_os = "macos",
            target_os = "linux",
            target_os = "windows",
            target_os = "android"
        ))]
        match &self.handle {
            #[cfg(target_os = "macos")]
            GpuFrameHandle::PixelBuffer(buffer) => buffer.has_producer_fence(),
            #[cfg(target_os = "linux")]
            GpuFrameHandle::Dmabuf(dmabuf) => dmabuf.has_producer_fence(),
            #[cfg(target_os = "windows")]
            GpuFrameHandle::SharedTexture(texture) => texture.has_producer_fence(),
            #[cfg(target_os = "android")]
            GpuFrameHandle::HardwareBuffer(buffer) => buffer.has_producer_fence(),
        }
    }

    pub fn on_release(mut self, f: impl FnOnce() + Send + 'static) -> Self {
        release::replace(&mut self.release, f);
        self
    }

    /// Buffer dimensions `[width, height]` in pixels before applying [`Self::orient`]. Returns
    /// `None` on macOS if the underlying `CVPixelBuffer` fails format or dimension inspection
    /// (which [`NativeSurface::push_gpu_frame`] will also reject).
    pub fn size(&self) -> Option<[u32; 2]> {
        #[cfg(not(any(
            target_os = "macos",
            target_os = "linux",
            target_os = "windows",
            target_os = "android"
        )))]
        match self.handle {}
        #[cfg(any(
            target_os = "macos",
            target_os = "linux",
            target_os = "windows",
            target_os = "android"
        ))]
        match &self.handle {
            #[cfg(target_os = "macos")]
            GpuFrameHandle::PixelBuffer(buffer) => buffer.info().ok().map(|(size, _, _)| size),
            #[cfg(target_os = "linux")]
            GpuFrameHandle::Dmabuf(dmabuf) => Some(dmabuf.size()),
            #[cfg(target_os = "windows")]
            GpuFrameHandle::SharedTexture(texture) => Some(texture.size()),
            #[cfg(target_os = "android")]
            GpuFrameHandle::HardwareBuffer(buffer) => Some(buffer.size()),
        }
    }

    /// Upright dimensions `[width, height]` in pixels after applying [`Self::orient`].
    pub fn upright_size(&self) -> Option<[u32; 2]> {
        self.size().map(|size| self.orient.upright(size))
    }

    /// Borrows the wrapped platform-native handle.
    pub const fn handle(&self) -> &GpuFrameHandle {
        &self.handle
    }

    /// Consumes this frame and returns the wrapped platform-native handle, transferring any
    /// attached [`Self::with_producer_fence`] and [`Self::on_release`] callback onto the handle so
    /// the callback does not fire prematurely. Metadata overrides (`orient`, `color`,
    /// `hdr_peak_nits`) are discarded.
    pub fn into_handle(self) -> GpuFrameHandle {
        attach_sync(self.handle, self.fence, self.release)
    }

    pub(crate) fn into_frame(
        self,
        frame_id: u64,
        orient: Orient,
    ) -> Result<Frame, crate::frame::FrameError> {
        #[cfg(not(any(
            target_os = "macos",
            target_os = "linux",
            target_os = "windows",
            target_os = "android"
        )))]
        {
            let _ = (frame_id, orient);
            match self.handle {}
        }
        #[cfg(any(
            target_os = "macos",
            target_os = "linux",
            target_os = "windows",
            target_os = "android"
        ))]
        {
        let GpuFrame { handle, fence, orient: _, color, hdr_peak_nits, release } = self;
        let handle = attach_sync(handle, fence, release);
        if !orient.is_valid() {
            return Err(crate::frame::FrameError::InvalidOrient(orient));
        }
        match handle {
            #[cfg(target_os = "macos")]
            GpuFrameHandle::PixelBuffer(buffer) => {
                let (size, format, detected_color) =
                    buffer.info().map_err(crate::frame::FrameError::HandleInspectionFailed)?;
                let color = color.unwrap_or(detected_color);
                let hdr_peak_nits =
                    resolve_hdr_peak_nits(color.transfer, hdr_peak_nits, || buffer.hdr_peak_nits());
                Ok(Frame::from_source(frame_id, Source::PixelBuffer(buffer), size, format, color, hdr_peak_nits, orient, crate::frame::FrameStorageKind::Gpu))
            }
            #[cfg(target_os = "linux")]
            GpuFrameHandle::Dmabuf(mut dmabuf) => {
                let size = dmabuf.size();
                if size.contains(&0) || size.iter().any(|v| *v > crate::frame::MAX_FRAME_DIMENSION) {
                    return Err(crate::frame::FrameError::InvalidCodedSize(size));
                }
                if let Some(color) = color {
                    dmabuf = dmabuf.with_color(color);
                }
                let (format, color) = (dmabuf.format(), dmabuf.color());
                let hdr_peak_nits =
                    resolve_hdr_peak_nits(color.transfer, hdr_peak_nits, || dmabuf.hdr_peak_nits());
                Ok(Frame::from_source(frame_id, Source::Dmabuf(dmabuf), size, format, color, hdr_peak_nits, orient, crate::frame::FrameStorageKind::Gpu))
            }
            #[cfg(target_os = "windows")]
            GpuFrameHandle::SharedTexture(texture) => {
                let size = texture.size();
                if size.contains(&0) || size.iter().any(|v| *v > crate::frame::MAX_FRAME_DIMENSION) {
                    return Err(crate::frame::FrameError::InvalidCodedSize(size));
                }
                let format = texture.format();
                if format.biplanar_bpc().is_some() && (!size[0].is_multiple_of(2) || !size[1].is_multiple_of(2)) {
                    return Err(crate::frame::FrameError::OddBiplanarDimensions { format, size });
                }
                let color = color.unwrap_or_else(|| texture.color());
                let hdr_peak_nits = resolve_hdr_peak_nits(color.transfer, hdr_peak_nits, || {
                    texture.hdr_peak_nits()
                });
                Ok(Frame::from_source(frame_id, Source::Shared(texture), size, format, color, hdr_peak_nits, orient, crate::frame::FrameStorageKind::Gpu))
            }
            #[cfg(target_os = "android")]
            GpuFrameHandle::HardwareBuffer(mut buffer) => {
                let size = buffer.size();
                if size.contains(&0) || size.iter().any(|v| *v > crate::frame::MAX_FRAME_DIMENSION) {
                    return Err(crate::frame::FrameError::InvalidCodedSize(size));
                }
                if let Some(color) = color {
                    buffer = buffer.with_color(color);
                }
                let (format, color) = (buffer.format(), buffer.color());
                let hdr_peak_nits =
                    resolve_hdr_peak_nits(color.transfer, hdr_peak_nits, || buffer.hdr_peak_nits());
                Ok(Frame::from_source(frame_id, Source::HardwareBuffer(buffer), size, format, color, hdr_peak_nits, orient, crate::frame::FrameStorageKind::Gpu))
            }
        }
        }
    }
}

fn attach_sync(
    handle: GpuFrameHandle,
    fence: Option<ProducerFence>,
    release: Option<Arc<release::ReleaseGuard>>,
) -> GpuFrameHandle {
    #[cfg(not(any(
        target_os = "macos",
        target_os = "linux",
        target_os = "windows",
        target_os = "android"
    )))]
    {
        drop(fence);
        drop(release);
        match handle {}
    }
    #[cfg(any(
        target_os = "macos",
        target_os = "linux",
        target_os = "windows",
        target_os = "android"
    ))]
    {
        let handle = match fence {
            None => handle,
            Some(fence) => match handle {
                #[cfg(target_os = "macos")]
                GpuFrameHandle::PixelBuffer(b) => {
                    GpuFrameHandle::PixelBuffer(b.with_producer_fence(fence))
                }
                #[cfg(target_os = "linux")]
                GpuFrameHandle::Dmabuf(d) => GpuFrameHandle::Dmabuf(d.with_producer_fence(fence)),
                #[cfg(target_os = "windows")]
                GpuFrameHandle::SharedTexture(t) => {
                    GpuFrameHandle::SharedTexture(t.with_producer_fence(fence))
                }
                #[cfg(target_os = "android")]
                GpuFrameHandle::HardwareBuffer(b) => {
                    GpuFrameHandle::HardwareBuffer(b.with_producer_fence(fence))
                }
            },
        };
        let Some(guard) = release else {
            return handle;
        };
        match handle {
            #[cfg(target_os = "macos")]
            GpuFrameHandle::PixelBuffer(buffer) => {
                GpuFrameHandle::PixelBuffer(buffer.on_release(move || drop(guard)))
            }
            #[cfg(target_os = "linux")]
            GpuFrameHandle::Dmabuf(dmabuf) => {
                GpuFrameHandle::Dmabuf(dmabuf.on_read(move |_result| drop(guard)))
            }
            #[cfg(target_os = "windows")]
            GpuFrameHandle::SharedTexture(mut texture) => {
                texture.set_release_guard(guard);
                GpuFrameHandle::SharedTexture(texture)
            }
            #[cfg(target_os = "android")]
            GpuFrameHandle::HardwareBuffer(buffer) => {
                buffer.set_release_guard(guard);
                GpuFrameHandle::HardwareBuffer(buffer)
            }
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows", target_os = "android", test))]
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

    /// Shows a completed frame from an external GPU producer ([`GpuFrame`]), using its configured
    /// [`GpuFrame::orient`], color metadata, HDR peak luminance, and release callback.
    ///
    /// Existing platform-specific methods (`push` / `push_oriented` on macOS, `push_dmabuf` /
    /// `push_dmabuf_oriented` on Linux, `push_shared` / `push_shared_oriented` on Windows) remain
    /// available and share the same validation and import paths.
    pub fn push_gpu_frame(&self, frame: GpuFrame, frame_id: u64) -> Result<(), String> {
        let orient = frame.orient;
        self.push_gpu_frame_oriented(frame, frame_id, orient)
    }

    /// Like [`Self::push_gpu_frame`], overriding the frame's orientation with `orient`.
    /// Placement uses `orient.upright(size)`; see [`Orient`].
    pub fn push_gpu_frame_oriented(
        &self,
        frame: GpuFrame,
        frame_id: u64,
        orient: Orient,
    ) -> Result<(), String> {
        let frame = frame.into_frame(frame_id, orient).map_err(String::from)?;
        self.replace(frame);
        Ok(())
    }
}
