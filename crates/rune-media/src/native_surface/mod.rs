//! Latest-wins video frames. macOS imports IOSurface-backed CoreVideo buffers without a copy;
//! Windows reads D3D shared textures from another process or API (`windows`), Linux dmabufs
//! (`linux`), and Android `AHardwareBuffer`s (`android`).
//! CPU byte frames provide a portable source and a reference for headless verification.

#[cfg(target_os = "android")]
pub mod android;
#[cfg(all(test, not(target_os = "android")))]
#[path = "android/abi.rs"]
mod android_abi;
#[cfg(test)]
mod android_tests;
#[cfg(test)]
mod completion_tests;
#[cfg(any(target_os = "linux", test))]
mod dmabuf_barrier;
#[cfg(test)]
mod dmabuf_barrier_tests;
#[cfg(any(target_os = "linux", test))]
mod dmabuf_format;
#[cfg(test)]
mod dmabuf_format_tests;
mod fence;
#[cfg(test)]
mod fence_tests;
mod gpu_frame;
#[cfg(test)]
mod gpu_frame_tests;
#[cfg(test)]
#[path = "tests.rs"]
mod gpu_tests;
mod hdr;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod hdr_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod importer_tests;
#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(test)]
mod observer_tests;
#[cfg(test)]
mod orient_tests;
#[cfg(test)]
mod place_tests;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "windows")]
mod dxbc;
mod pipeline;
mod release;
#[cfg(test)]
mod release_tests;
#[cfg(test)]
mod transfer_tests;
#[cfg(all(test, not(target_os = "windows")))]
#[path = "windows/format.rs"]
mod win_format;
#[cfg(test)]
mod win_format_tests;
#[cfg(target_os = "windows")]
pub mod windows;
pub use fence::{FenceWaitMode, ProducerFence};
pub use gpu_frame::{GpuFrame, GpuFrameContract, GpuFrameHandle};
pub use hdr::{
    DEFAULT_HDR_PEAK_NITS, PQ_PEAK_NITS, SDR_REFERENCE_WHITE_NITS, hlg_to_linear_edr_rgb, pq_eotf,
    pq_inv_eotf, tone_map_bt2390,
};
pub use pipeline::{ImportResidency, ImportedSurface, SurfaceImporter, SurfaceRenderer};
pub use pipeline::{ExternalSurface, ExternalTextureColorSpace, ExternalTextureOptions, external_texture_descriptor};
#[doc(hidden)]
pub use pipeline::Building;
pub use rune_image::ColorGamut;
#[doc(hidden)]
pub use rune_image::place;
pub use rune_image::place::ImageFilter;
pub use rune_image::place::SurfaceFit;
pub use rune_image::place::SurfacePlace;
use rune_core::time::Instant;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Monotonic revisions across all `NativeSurface` instances, so each new surface and each visible
/// mutation gets a unique value without holding `Arc<Frame>` alive or risking pointer ABA reuse.
static NEXT_REVISION: AtomicU64 = AtomicU64::new(1);

fn next_revision() -> u64 {
    NEXT_REVISION.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Matrix {
    Bt601,
    Bt709,
    /// ITU-R BT.2020 non-constant luminance (`Kr = 0.2627`, `Kb = 0.0593`).
    Bt2020,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transfer {
    Srgb,
    Bt709,
    Linear,
    /// SMPTE ST 2084 / ITU-R BT.2100 Perceptual Quantizer (H.273 code 16).
    /// Decodes to display-referred linear EDR normalized so `1.0 == 203 cd/m²` (BT.2408).
    Pq,
    /// ARIB STD-B67 / ITU-R BT.2100 Hybrid Log-Gamma (H.273 code 18).
    /// Decodes via the BT.2100 inverse OETF and 1000 `cd/m²` nominal OOTF (`γ = 1.2`),
    /// normalized so 75% HLG equals `1.0`.
    Hlg,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Bgra,
    Rgba16Float,
    Nv12Video,
    Nv12Full,
    /// 10-bit 4:2:0 biplanar video range (CoreVideo `'x420'`, P010 left-aligned in `u16` high 10 bits).
    P010Video,
    /// 10-bit 4:2:0 biplanar full range (CoreVideo `'xf20'`, P010 left-aligned in `u16` high 10 bits).
    P010Full,
}
impl Format {
    pub(crate) const fn packed_bpp(self) -> Option<usize> {
        match self {
            Self::Bgra => Some(4),
            Self::Rgba16Float => Some(8),
            Self::Nv12Video | Self::Nv12Full | Self::P010Video | Self::P010Full => None,
        }
    }

    /// Bytes per sample component for 4:2:0 biplanar formats (`1` for NV12, `2` for P010), or
    /// `None` for single-plane packed formats.
    pub(crate) const fn biplanar_bpc(self) -> Option<usize> {
        match self {
            Self::Bgra | Self::Rgba16Float => None,
            Self::Nv12Video | Self::Nv12Full => Some(1),
            Self::P010Video | Self::P010Full => Some(2),
        }
    }

    /// Expected packed byte lengths `[plane0, plane1]` for a `width x height` frame (even dims for 4:2:0).
    pub(crate) const fn plane_byte_sizes(self, width: usize, height: usize) -> [usize; 2] {
        let n = width * height;
        if let Some(bpp) = self.packed_bpp() {
            [n * bpp, 0]
        } else if let Some(bpc) = self.biplanar_bpc() {
            [n * bpc, (n / 2) * bpc]
        } else {
            [0, 0]
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColorInfo {
    pub matrix: Matrix,
    pub transfer: Transfer,
    pub gamut: ColorGamut,
}
impl Default for ColorInfo {
    fn default() -> Self {
        Self { matrix: Matrix::Bt709, transfer: Transfer::Srgb, gamut: ColorGamut::Srgb }
    }
}

/// Immutable packed planes. Biplanar 4:2:0 (NV12/P010) plane 0 is Y, plane 1 is interleaved CbCr.
pub struct ByteFrame {
    pub width: u32,
    pub height: u32,
    pub format: Format,
    pub color: ColorInfo,
    pub planes: [Vec<u8>; 2],
}

/// A browser `<video>` element whose current decoded frame is copied into a pooled `Rgba8Unorm`
/// texture by `SurfaceImporter` on `wasm32` when `web-video` is enabled.
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
pub(crate) struct WebVideoFrame(web_sys::HtmlVideoElement);

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
impl WebVideoFrame {
    pub(crate) fn video(&self) -> &web_sys::HtmlVideoElement {
        &self.0
    }
}

pub(crate) enum Source {
    Bytes(ByteFrame),
    #[cfg(target_os = "macos")]
    PixelBuffer(macos::PixelBuffer),
    #[cfg(target_os = "windows")]
    Shared(windows::SharedTexture),
    /// A video decoder's NV12 picture and the fence value that marks it written.
    #[cfg(target_os = "windows")]
    Decoded(Arc<windows::DecodedPlanes>, u64),
    #[cfg(target_os = "linux")]
    Dmabuf(linux::Dmabuf),
    #[cfg(target_os = "android")]
    HardwareBuffer(android::HardwareBuffer),
    /// A browser `<video>` frame copied via `Queue::copy_external_image_to_texture`.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
    WebVideo(WebVideoFrame),
}
#[doc(hidden)]
pub struct Frame {
    pub id: u64,
    /// Drops before `release` so backing handles release before pool callbacks run.
    pub(crate) source: Source,
    pub size: [u32; 2],
    pub format: Format,
    pub color: ColorInfo,
    pub(crate) hdr_peak_nits: Option<f32>,
    pub orient: Orient,
    pub(crate) meta: crate::frame::FrameMeta,
    pub(crate) release: Option<Arc<release::ReleaseGuard>>,
}

pub(crate) use hdr::sanitize_peak_nits;
pub(crate) use release::replace as replace_release;

/// How a frame's buffer turns into its upright picture: a quarter-turn rotation and/or flip,
/// applied while sampling without rotating the element's layout or hit-testing box. The matrix
/// maps centred upright screen coordinates (`y` down) to centred buffer coordinates:
/// `buffer = [m0 m1; m2 m3] * upright`.
///
/// Only the eight signed 2×2 permutation matrices (`is_valid`) are accepted by oriented push
/// methods. When [`Self::swaps`] is true, width and height trade places: placement (`SurfaceFit`,
/// `SurfacePlace`, and unscaled 1:1 sampling) fits `orient.upright([buf_w, buf_h])` inside the
/// element rectangle, so size the element to the upright dimensions (divided by display scale)
/// to avoid letterboxing or cropping. [`NativeSurface::set_mirrored`] flips horizontally in
/// upright (post-`orient`) image space.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Orient(pub [i8; 4]);

impl Default for Orient {
    fn default() -> Self {
        Self::UP
    }
}

impl Orient {
    /// Upright identity (`buffer = upright`).
    pub const UP: Self = Self([1, 0, 0, 1]);
    /// Buffer turned 90° clockwise to stand upright (buffer top-left -> upright top-right).
    pub const ROTATE_90_CW: Self = Self([0, 1, -1, 0]);
    /// Buffer turned 180° to stand upright (buffer top-left -> upright bottom-right).
    pub const ROTATE_180: Self = Self([-1, 0, 0, -1]);
    /// Buffer turned 270° clockwise / 90° counter-clockwise (buffer top-left -> upright bottom-left).
    pub const ROTATE_270_CW: Self = Self([0, -1, 1, 0]);
    /// Horizontal mirror (buffer top-left -> upright top-right).
    pub const FLIP_H: Self = Self([-1, 0, 0, 1]);
    /// Vertical flip (buffer top-left -> upright bottom-left).
    pub const FLIP_V: Self = Self([1, 0, 0, -1]);
    /// Reflection across the main diagonal (`buffer = (y, x)`).
    pub const TRANSPOSE: Self = Self([0, 1, 1, 0]);
    /// Reflection across the anti-diagonal (`buffer = (w - 1 - y, h - 1 - x)`).
    pub const TRANSVERSE: Self = Self([0, -1, -1, 0]);

    /// From an affine transform taking buffer to upright coordinates (`x' = a x + c y`,
    /// `y' = b x + d y`), such as AVFoundation's `preferredTransform`. Anything but a quarter
    /// turn or flip is drawn upright as is.
    pub fn from_transform(a: f64, b: f64, c: f64, d: f64) -> Self {
        let m = [a, b, c, d].map(|v| v.round());
        let unit = m.iter().all(|v| v.abs() <= 1.0) && m.iter().zip([a, b, c, d]).all(|(r, v)| (r - v).abs() < 1e-3);
        let quarter = (m[0] != 0.0 && m[3] != 0.0 && m[1] == 0.0 && m[2] == 0.0) || (m[0] == 0.0 && m[3] == 0.0 && m[1] != 0.0 && m[2] != 0.0);
        // Orthogonal, so the inverse is the transpose: [a b; c d].
        if unit && quarter { Self(m.map(|v| v as i8)) } else { Self::UP }
    }

    /// Whether this matrix is one of the eight quarter-turn rotations and/or flips.
    pub const fn is_valid(self) -> bool {
        matches!(self.0, [1 | -1, 0, 0, 1 | -1] | [0, 1 | -1, 1 | -1, 0])
    }

    /// Whether width and height trade places.
    pub const fn swaps(self) -> bool {
        self.0[0] == 0
    }

    /// The upright size of a buffer of `size`.
    pub const fn upright(self, [w, h]: [u32; 2]) -> [u32; 2] {
        if self.swaps() { [h, w] } else { [w, h] }
    }
}

fn validate_orient(orient: Orient) -> Result<(), String> {
    if orient.is_valid() {
        Ok(())
    } else {
        Err("video orientation must be a quarter-turn rotation or flip".into())
    }
}

/// Submit is a CPU monotonic timestamp. Completion is callback-observed CPU time;
/// GPU start/end are render-pass timestamp-query seconds on the GPU clock, not `Instant`
/// or display time. Their difference is GPU duration; the epoch is backend-specific.
/// GPU times are absent when unsupported, overridden by caller timing, all timing slots are
/// in flight, or no drawn surface has an observer (`set_observer`). CPU submission/completion notifications are still delivered.
#[derive(Clone, Debug)]
pub struct FrameTiming {
    pub frame_id: u64,
    pub submitted_at: Instant,
    pub completed_at: Option<Instant>,
    pub gpu_start_seconds: Option<f64>,
    pub gpu_end_seconds: Option<f64>,
}
pub type FrameObserver = Arc<dyn Fn(FrameTiming) + Send + Sync>;
struct State {
    latest: Option<Arc<Frame>>,
    revision: u64,
    waker: Option<rune_core::Waker>,
    observer: Option<FrameObserver>,
    timing: Option<FrameTiming>,
    submitted: u64,
    completed: u64,
    error: Option<String>,
    mirrored: bool,
    /// The player feeding this surface, pulled once per frame that draws it.
    video: Option<Arc<crate::video::Shared>>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            latest: None,
            revision: next_revision(),
            waker: None,
            observer: None,
            timing: None,
            submitted: 0,
            completed: 0,
            error: None,
            mirrored: false,
            video: None,
        }
    }
}
/// Clones share a single bounded slot; pushing never queues frames behind the decoder.
///
/// Pure retained frame handle: per-draw placement ([`SurfacePlace`]) and sampling filter
/// ([`ImageFilter`]) live on [`SurfaceDraw`], so multiple draws share one handle independently
/// without duplicating GPU frames.
#[derive(Clone, Default)]
pub struct NativeSurface(Arc<Mutex<State>>);
impl std::fmt::Debug for NativeSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("NativeSurface").field(&self.key()).finish()
    }
}
impl NativeSurface {
    pub fn new() -> Self {
        Self::default()
    }
    pub(crate) fn with_video(video: Arc<crate::video::Shared>) -> Self {
        let surface = Self::default();
        surface.0.lock().unwrap_or_else(|e| e.into_inner()).video = Some(video);
        surface
    }
    #[doc(hidden)]
    pub fn video(&self) -> Option<Arc<crate::video::Shared>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).video.clone()
    }
    /// Pull this frame's picture from the surface's video, if it has one.
    #[doc(hidden)]
    pub fn pull_video(&self, clock: crate::video::Clock, wake: &Arc<rune_core::live::Wake>) -> Option<crate::video::Pulled> {
        let video = self.video()?;
        Some(video.pull(self, clock, wake))
    }
    pub fn set_waker(&self, waker: rune_core::Waker) {
        // The replaced waker's captures drop after the lock: one may read this surface's counts
        // and would deadlock here.
        let old = self.0.lock().unwrap_or_else(|e| e.into_inner()).waker.replace(waker);
        drop(old);
    }
    pub fn set_observer(&self, observer: FrameObserver) {
        let old = self.0.lock().unwrap_or_else(|e| e.into_inner()).observer.replace(observer);
        drop(old);
    }
    /// Whether an observer listens: only then does a draw read GPU times.
    #[doc(hidden)]
    pub fn observed(&self) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).observer.is_some()
    }
    pub fn timing(&self) -> Option<FrameTiming> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).timing.clone()
    }
    /// Counts draws submitted/completed (the same source frame may be drawn more than once).
    pub fn counts(&self) -> (u64, u64) {
        let s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        (s.submitted, s.completed)
    }
    pub fn last_error(&self) -> Option<String> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).error.clone()
    }
    pub fn clear(&self) {
        let (old, wake) = {
            let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
            let old = s.latest.take();
            if old.is_some() {
                s.revision = next_revision();
            }
            (old, s.waker.clone())
        };
        drop(old);
        if let Some(wake) = wake {
            wake();
        }
    }
    /// Flip the image horizontally at draw time, about its centre, for a front-camera preview.
    /// Pixels are untouched, so stills taken from the same buffers stay unmirrored. Clones
    /// share the flag. A change wakes the app and redraws the current frame; no push is needed.
    ///
    /// ```
    /// let preview = rune_media::NativeSurface::new();
    /// preview.set_mirrored(true); // front camera
    /// // el().native_surface(&preview, rune_media::SurfaceFit::Fill) fills and crops, mirrored.
    /// assert!(preview.is_mirrored());
    /// ```
    pub fn set_mirrored(&self, mirrored: bool) {
        let wake = {
            let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if s.mirrored == mirrored {
                return;
            }
            s.mirrored = mirrored;
            s.revision = next_revision();
            s.waker.clone()
        };
        if let Some(wake) = wake {
            wake();
        }
    }
    pub fn is_mirrored(&self) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).mirrored
    }
    pub fn push_bytes(&self, frame: ByteFrame, frame_id: u64) -> Result<(), String> {
        self.push_bytes_oriented_with_peak(frame, frame_id, Orient::UP, None)
    }
    /// Like [`Self::push_bytes`], attaching an explicit HDR content peak luminance in `cd/m²`
    /// (nits) for BT.2390 tone mapping of `Transfer::Pq` and `Transfer::Hlg` frames.
    pub fn push_bytes_with_peak_nits(&self, frame: ByteFrame, frame_id: u64, peak_nits: f32) -> Result<(), String> {
        self.push_bytes_oriented_with_peak(frame, frame_id, Orient::UP, Some(hdr::sanitize_peak_nits(peak_nits)))
    }
    /// Like [`Self::push_bytes`], turning or flipping the frame with `orient` while sampling.
    /// Placement uses `orient.upright([frame.width, frame.height])`; see [`Orient`].
    pub fn push_bytes_oriented(&self, frame: ByteFrame, frame_id: u64, orient: Orient) -> Result<(), String> {
        self.push_bytes_oriented_with_peak(frame, frame_id, orient, None)
    }
    fn push_bytes_oriented_with_peak(&self, frame: ByteFrame, frame_id: u64, orient: Orient, hdr_peak_nits: Option<f32>) -> Result<(), String> {
        validate_orient(orient)?;
        let size = [frame.width, frame.height];
        gpu_frame::validate_gpu_size(size)?;
        gpu_frame::validate_biplanar_size(frame.format, size)?;
        let sizes = frame.format.plane_byte_sizes(size[0] as usize, size[1] as usize);
        if frame.planes[0].len() != sizes[0] || frame.planes[1].len() != sizes[1] {
            return Err("video plane length does not match dimensions".into());
        }
        let (format, color) = (frame.format, frame.color);
        self.replace(Frame::from_source(frame_id, Source::Bytes(frame), size, format, color, hdr_peak_nits, orient, crate::frame::FrameStorageKind::Cpu));
        Ok(())
    }
    #[cfg(target_os = "macos")]
    pub fn push(&self, buffer: macos::PixelBuffer, frame_id: u64) -> Result<(), String> {
        self.push_oriented(buffer, frame_id, Orient::UP)
    }
    /// Like [`Self::push`], turning or flipping the frame with `orient` while sampling.
    /// Placement uses `orient.upright(size)`; see [`Orient`].
    #[cfg(target_os = "macos")]
    pub fn push_oriented(&self, buffer: macos::PixelBuffer, frame_id: u64, orient: Orient) -> Result<(), String> {
        validate_orient(orient)?;
        let (size, format, color) = buffer.info()?;
        let hdr_peak_nits = matches!(color.transfer, Transfer::Pq | Transfer::Hlg)
            .then(|| buffer.hdr_peak_nits())
            .flatten();
        self.replace(Frame::from_source(frame_id, Source::PixelBuffer(buffer), size, format, color, hdr_peak_nits, orient, crate::frame::FrameStorageKind::Gpu));
        Ok(())
    }
    /// Shows the frame in a D3D shared texture (`windows::SharedTexture`), read on Rune's D3D12
    /// device the first time it draws.
    #[cfg(target_os = "windows")]
    pub fn push_shared(&self, texture: windows::SharedTexture, frame_id: u64) -> Result<(), String> {
        self.push_shared_oriented(texture, frame_id, Orient::UP)
    }
    /// Like [`Self::push_shared`], turning or flipping the frame with `orient` while sampling.
    /// Placement uses `orient.upright(size)`; see [`Orient`].
    #[cfg(target_os = "windows")]
    pub fn push_shared_oriented(&self, texture: windows::SharedTexture, frame_id: u64, orient: Orient) -> Result<(), String> {
        validate_orient(orient)?;
        let (size, format, color) = (texture.size(), texture.format(), texture.color());
        gpu_frame::validate_gpu_size(size)?;
        gpu_frame::validate_biplanar_size(format, size)?;
        let hdr_peak_nits = gpu_frame::resolve_hdr_peak_nits(color.transfer, texture.hdr_peak_nits(), || None);
        self.replace(Frame::from_source(frame_id, Source::Shared(texture), size, format, color, hdr_peak_nits, orient, crate::frame::FrameStorageKind::Gpu));
        Ok(())
    }
    /// Shows the frame in a dmabuf (`linux::Dmabuf`), read on Rune's Vulkan device the first time
    /// it draws.
    #[cfg(target_os = "linux")]
    pub fn push_dmabuf(&self, frame: linux::Dmabuf, frame_id: u64) -> Result<(), String> {
        self.push_dmabuf_oriented(frame, frame_id, Orient::UP)
    }
    /// Like [`Self::push_dmabuf`], turning or flipping the frame with `orient` while sampling.
    /// Placement uses `orient.upright(size)`; see [`Orient`].
    #[cfg(target_os = "linux")]
    pub fn push_dmabuf_oriented(&self, frame: linux::Dmabuf, frame_id: u64, orient: Orient) -> Result<(), String> {
        validate_orient(orient)?;
        let (size, format, color) = (frame.size(), frame.format(), frame.color());
        gpu_frame::validate_gpu_size(size)?;
        let hdr_peak_nits = gpu_frame::resolve_hdr_peak_nits(color.transfer, frame.hdr_peak_nits(), || None);
        self.replace(Frame::from_source(frame_id, Source::Dmabuf(frame), size, format, color, hdr_peak_nits, orient, crate::frame::FrameStorageKind::Gpu));
        Ok(())
    }
    /// Shows a decoded NV12 picture (`video::windows`), sampled in place once its fence reaches
    /// `value`.
    #[cfg(target_os = "windows")]
    pub(crate) fn push_decoded(&self, planes: Arc<windows::DecodedPlanes>, value: u64, frame_id: u64, format: Format, color: ColorInfo, orient: Orient) {
        let size = planes.size;
        self.replace(Frame::from_source(frame_id, Source::Decoded(planes, value), size, format, color, None, orient, crate::frame::FrameStorageKind::Gpu));
    }
    /// Shows the current decoded frame of a browser `<video>` element (`video::web`), copied into
    /// a pooled `Rgba8Unorm` GPU texture when imported.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
    pub(crate) fn push_web_video(&self, video: web_sys::HtmlVideoElement, size: [u32; 2], frame_id: u64) -> Result<Option<rune_core::Waker>, String> {
        if size.contains(&0) || size.iter().any(|v| *v > 16384) {
            return Err("video size must be 1..16384".into());
        }
        // The player calls the waker after releasing its locks.
        Ok(self.publish_arc(Arc::new(Frame::from_source(frame_id, Source::WebVideo(WebVideoFrame(video)), size, Format::Bgra, ColorInfo::default(), None, Orient::UP, crate::frame::FrameStorageKind::Gpu))))
    }
    fn replace(&self, frame: Frame) { self.replace_arc(Arc::new(frame)); }
    pub(crate) fn replace_arc(&self, frame: Arc<Frame>) { if let Some(wake) = self.publish_arc(frame) { wake(); } }
    fn publish_arc(&self, frame: Arc<Frame>) -> Option<rune_core::Waker> {
        let (old, wake) = {
            let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
            s.revision = next_revision();
            (s.latest.replace(frame), s.waker.clone())
        };
        drop(old); // CoreVideo release never runs under the mailbox lock.
        wake
    }
    #[doc(hidden)]
    pub fn latest(&self) -> Option<Arc<Frame>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).latest.clone()
    }
    #[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-video"))]
    fn latest_mirrored(&self) -> Option<(Arc<Frame>, bool)> {
        let s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        s.latest.clone().map(|f| (f, s.mirrored))
    }
    pub(crate) fn latest_snapshot(&self) -> Option<(Arc<Frame>, bool, u64)> {
        let s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        s.latest.clone().map(|f| (f, s.mirrored, s.revision))
    }
    pub(crate) fn set_error(&self, error: Option<String>) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).error = error;
    }
    #[doc(hidden)]
    pub fn key(&self) -> usize {
        Arc::as_ptr(&self.0) as usize
    }
    /// Monotonic revision of the picture this surface shows (its latest frame and mirror flag),
    /// unique across surfaces and bumped whenever what draws changes.
    #[doc(hidden)]
    pub fn revision(&self) -> u64 {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).revision
    }
    #[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-video"))]
    fn report(&self, timing: FrameTiming) {
        let observer = {
            // Called from wgpu's work-done callbacks, where a panic could abort the process.
            let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if timing.completed_at.is_some() {
                s.completed += 1;
            } else {
                s.submitted += 1;
            }
            if s.timing.as_ref().is_none_or(|old| old.submitted_at <= timing.submitted_at) {
                s.timing = Some(timing.clone());
            }
            s.observer.clone()
        };
        if let Some(f) = observer {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || f(timing))).ok();
        }
    }
}

/// A device Rune made, `presented` when it draws a window: its GPU is the one shared-texture
/// producers render on (`windows::adapter_luid`, `linux::import_target`).
#[doc(hidden)]
pub fn note_device(device: &wgpu::Device, presented: bool) {
    #[cfg(target_os = "windows")]
    if presented {
        windows::note_adapter(device);
    }
    #[cfg(target_os = "linux")]
    if presented { linux::note_device(device); }
    #[cfg(target_os = "android")]
    if presented { android::note_device(device); }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "android")))]
    let _ = (device, presented);
}

/// Lets go of a removed D3D12 device that video decoding still holds (the last window's, and
/// the decoders' D3D11 device on it), so a new device can be made on its adapter: D3D12 gives
/// a process one device per adapter, and the removed one again while anything holds it. Rune
/// calls it before it makes a device. Nothing off Windows.
#[doc(hidden)]
pub fn release_removed_device() {
    #[cfg(target_os = "windows")]
    {
        windows::release_removed_device();
        crate::video::release_removed_device();
    }
}

/// Unclipped sentinel matching `rune_paint::NO_CLIP`.
pub(super) const NO_CLIP: [f32; 4] = [-1e6, -1e6, 1e6, 1e6];

/// A node's video draw in painter order. Geometry is already in device pixels.
#[derive(Clone, Debug)]
pub struct SurfaceDraw {
    pub surface: NativeSurface,
    pub fit: SurfaceFit,
    /// Anchor and 1:1 unscaled placement inside `rect` ([`SurfacePlace::CENTRED`] by default).
    pub place: SurfacePlace,
    /// Sampling filter used when scaling the surface ([`ImageFilter::Linear`] by default).
    pub filter: ImageFilter,
    pub before_instance: u32,
    pub rect: [f32; 4],
    pub radii: [f32; 4],
    pub clip: [f32; 4],
    /// Packed as `render::Instance::fade`.
    pub fade: [u32; 4],
    pub opacity: f32,
}

/// Snapshot of what one [`SurfaceDraw`] draws and where, used by windows to skip unchanged
/// timer frames without keeping the drawn frame alive.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SurfaceStamp {
    revision: u64,
    place: SurfacePlace,
    filter: ImageFilter,
    fit: SurfaceFit,
    before_instance: u32,
    rect: [u32; 4],
    radii: [u32; 4],
    clip: [u32; 4],
    fade: [u32; 4],
    opacity: u32,
}

impl SurfaceDraw {
    /// Creates a draw for `surface` covering `rect` (in device pixels) with default placement
    /// ([`SurfaceFit::Fit`], [`SurfacePlace::CENTRED`]), [`ImageFilter::Linear`] sampling,
    /// `before_instance: 0`, zero radii/fade, unclipped bounds, and full opacity (`1.0`).
    pub const fn new(surface: NativeSurface, rect: [f32; 4]) -> Self {
        Self {
            surface,
            fit: SurfaceFit::Fit,
            place: SurfacePlace::CENTRED,
            filter: ImageFilter::Linear,
            before_instance: 0,
            rect,
            radii: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
            opacity: 1.0,
        }
    }

    /// Sets anchor and 1:1 unscaled placement for this draw ([`SurfacePlace::CENTRED`] by default).
    pub const fn with_place(mut self, place: SurfacePlace) -> Self {
        self.place = place;
        self
    }

    /// Sets how this draw samples the surface when scaled ([`ImageFilter::Linear`] by default).
    pub const fn with_image_filter(mut self, filter: ImageFilter) -> Self {
        self.filter = filter;
        self
    }

    /// How this draw samples the surface when scaled ([`ImageFilter::Linear`] by default).
    pub const fn image_filter(&self) -> ImageFilter {
        self.filter
    }

    #[doc(hidden)]
    pub fn stamp(&self) -> SurfaceStamp {
        SurfaceStamp {
            revision: self.surface.revision(),
            place: self.place,
            filter: self.filter,
            fit: self.fit,
            before_instance: self.before_instance,
            rect: self.rect.map(f32::to_bits),
            radii: self.radii.map(f32::to_bits),
            clip: self.clip.map(f32::to_bits),
            fade: self.fade,
            opacity: self.opacity.to_bits(),
        }
    }
}

/// Non-constant-luminance `(Kr, Kb)` weights for `matrix`.
pub(crate) const fn matrix_kr_kb(matrix: Matrix) -> (f32, f32) {
    match matrix {
        Matrix::Bt601 => (0.299, 0.114),
        Matrix::Bt709 => (0.2126, 0.0722),
        Matrix::Bt2020 => (0.2627, 0.0593),
    }
}

/// Converts linear-light RGB from `gamut` to extended-range linear sRGB (D65).
pub(crate) fn gamut_to_linear_srgb(lin: [f32; 3], gamut: ColorGamut) -> [f32; 3] {
    match gamut {
        ColorGamut::DisplayP3 => rune_core::color::linear_p3_to_srgb(lin),
        ColorGamut::Bt2020 => rune_core::color::linear_bt2020_to_srgb(lin),
        _ => lin,
    }
}

fn ycbcr_to_linear_srgb(y: f32, u: f32, v: f32, color: ColorInfo) -> [f32; 3] {
    let (kr, kb) = matrix_kr_kb(color.matrix);
    let r = y + 2.0 * (1.0 - kr) * v;
    let b = y + 2.0 * (1.0 - kb) * u;
    let g = (y - kr * r - kb * b) / (1.0 - kr - kb);
    let lin = hdr::decode_rgb_linear([r, g, b], color.transfer, color.gamut);
    gamut_to_linear_srgb(lin, color.gamut)
}

/// Independent scalar colour oracle: encoded 8-bit NV12 YCbCr -> extended-range linear sRGB.
pub fn nv12_reference(y: u8, cb: u8, cr: u8, format: Format, color: ColorInfo) -> [f32; 3] {
    let (y, u, v) = if format == Format::Nv12Video {
        ((y as f32 - 16.0) / 219.0, (cb as f32 - 128.0) / 224.0, (cr as f32 - 128.0) / 224.0)
    } else {
        (y as f32 / 255.0, (cb as f32 - 128.0) / 255.0, (cr as f32 - 128.0) / 255.0)
    };
    ycbcr_to_linear_srgb(y, u, v, color)
}

/// Independent scalar colour oracle: encoded 10-bit left-aligned P010 YCbCr (`code10 << 6`,
/// matching CoreVideo `'x420'`/`'xf20'` and `R16Unorm`/`Rg16Unorm`) -> extended-range linear sRGB.
///
/// Video-range (`Format::P010Video`) uses 10-bit nominal offsets `64..=940` (`4096..=60160`,
/// span `876 << 6 = 56064`) for luma and `512 ± 448` (`32768`, span `896 << 6 = 57344`) for
/// chroma. Full-range (`Format::P010Full`) scales against `1023 << 6 = 65472` (not `65535`).
pub fn p010_reference(y: u16, cb: u16, cr: u16, format: Format, color: ColorInfo) -> [f32; 3] {
    let (y, u, v) = if format == Format::P010Video {
        ((y as f32 - 4096.0) / 56_064.0, (cb as f32 - 32_768.0) / 57_344.0, (cr as f32 - 32_768.0) / 57_344.0)
    } else {
        (y as f32 / 65_472.0, (cb as f32 - 32_768.0) / 65_472.0, (cr as f32 - 32_768.0) / 65_472.0)
    };
    ycbcr_to_linear_srgb(y, u, v, color)
}
pub fn linear(x: f32, transfer: Transfer) -> f32 {
    match transfer {
        Transfer::Srgb => rune_core::color::srgb_decode(x),
        Transfer::Bt709 => {
            if x < 0.081 {
                x / 4.5
            } else {
                ((x + 0.099) / 1.099).powf(1.0 / 0.45)
            }
        }
        Transfer::Linear => x,
        Transfer::Pq => hdr::pq_to_linear_edr(x),
        Transfer::Hlg => hdr::hlg_to_linear_edr_scalar(x),
    }
}

/// Synthetic bars, gradient and one-pixel text-like strokes. No decoded content is copied by import.
pub fn synthetic(width: u32, height: u32, phase: u64) -> ByteFrame {
    let (w, h) = ((width.clamp(2, 16384) & !1) as usize, (height.clamp(2, 16384) & !1) as usize);
    let bars = [
        [235, 128, 128],
        [210, 16, 146],
        [170, 166, 16],
        [145, 54, 34],
        [106, 202, 222],
        [81, 90, 240],
        [41, 240, 110],
        [16, 128, 128],
    ];
    let mut y = vec![0; w * h];
    let mut uv = vec![128; w * h / 2];
    for row in 0..h {
        for x in 0..w {
            y[row * w + x] = if row < h / 3 {
                bars[x * 8 / w][0]
            } else if row < 2 * h / 3 {
                (16 + x * 219 / w) as u8
            } else if (x as u64).wrapping_add(phase).is_multiple_of(8) || row.is_multiple_of(9) {
                235
            } else {
                16
            };
        }
    }
    for row in 0..h / 6 {
        for x in 0..w / 2 {
            let bar = bars[x * 16 / w];
            let i = row * w + x * 2;
            uv[i] = bar[1];
            uv[i + 1] = bar[2];
        }
    }
    ByteFrame {
        width: w as u32,
        height: h as u32,
        format: Format::Nv12Video,
        color: ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Bt709, gamut: ColorGamut::Srgb },
        planes: [y, uv],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn latest_wins_and_releases_old_frames() {
        let surface = NativeSurface::new();
        surface.push_bytes(synthetic(16, 16, 0), 1).unwrap();
        let held = surface.latest().unwrap();
        let old = Arc::downgrade(&held);
        let producer = surface.clone();
        std::thread::spawn(move || {
            for id in 2..100 {
                producer.push_bytes(synthetic(16, 16, id), id).unwrap();
            }
        })
        .join()
        .unwrap();
        assert_eq!(surface.latest().unwrap().id, 99);
        assert!(old.upgrade().is_some());
        drop(held);
        assert!(old.upgrade().is_none());
        let newest = Arc::downgrade(&surface.latest().unwrap());
        surface.clear();
        assert!(newest.upgrade().is_none());
    }
    #[test]
    fn range_endpoints_and_neutral_chroma() {
        for gamut in [ColorGamut::Srgb, ColorGamut::DisplayP3, ColorGamut::Bt2020] {
            for matrix in [Matrix::Bt601, Matrix::Bt709, Matrix::Bt2020] {
                for transfer in [Transfer::Srgb, Transfer::Bt709, Transfer::Linear] {
                    let c = ColorInfo { matrix, transfer, gamut };
                    assert_eq!(nv12_reference(16, 128, 128, Format::Nv12Video, c), [0.0; 3]);
                    assert_eq!(p010_reference(64 << 6, 512 << 6, 512 << 6, Format::P010Video, c), [0.0; 3]);
                    for v in nv12_reference(235, 128, 128, Format::Nv12Video, c) {
                        assert!((v - 1.0).abs() < 1e-6, "{c:?}: nv12 white={v}");
                    }
                    for v in p010_reference(940 << 6, 512 << 6, 512 << 6, Format::P010Video, c) {
                        assert!((v - 1.0).abs() < 1e-6, "{c:?}: p010 video white={v}");
                    }
                    assert_eq!(nv12_reference(0, 128, 128, Format::Nv12Full, c), [0.0; 3]);
                    assert_eq!(p010_reference(0, 512 << 6, 512 << 6, Format::P010Full, c), [0.0; 3]);
                    for v in p010_reference(1023 << 6, 512 << 6, 512 << 6, Format::P010Full, c) {
                        assert!((v - 1.0).abs() < 1e-6, "{c:?}: p010 full white={v}");
                    }
                }
            }
        }
        // Pure BT.2020 primaries in 10-bit P010 video range produce extended linear sRGB within 1/1023.
        let bt2020_lin = ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Linear, gamut: ColorGamut::Bt2020 };
        let tol = 1.0 / 1023.0;
        for (codes, primary) in [
            ([294u16, 387, 960], [1.0f32, 0.0, 0.0]),
            ([658, 189, 100], [0.0, 1.0, 0.0]),
            ([116, 960, 476], [0.0, 0.0, 1.0]),
        ] {
            let got = p010_reference(codes[0] << 6, codes[1] << 6, codes[2] << 6, Format::P010Video, bt2020_lin);
            let want = rune_core::color::linear_bt2020_to_srgb(primary);
            for ch in 0..3 {
                assert!((got[ch] - want[ch]).abs() < tol, "primary {primary:?} ch {ch}: got={got:?}, want={want:?}");
            }
        }
        let bt2020_red = p010_reference(294 << 6, 387 << 6, 960 << 6, Format::P010Video, bt2020_lin);
        assert!(bt2020_red[0] > 1.65 && bt2020_red[1] < -0.12 && bt2020_red[2] < -0.01, "{bt2020_red:?}");
        // Display P3 primary red in NV12 full-range produces extended linear sRGB matching Color::p3.
        let srgb_red = nv12_reference(
            54,
            99,
            255,
            Format::Nv12Full,
            ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Srgb, gamut: ColorGamut::Srgb },
        );
        let p3_red = nv12_reference(
            54,
            99,
            255,
            Format::Nv12Full,
            ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Srgb, gamut: ColorGamut::DisplayP3 },
        );
        assert_eq!(p3_red, rune_core::color::linear_p3_to_srgb(srgb_red));
        assert!(p3_red[0] > 1.2, "Display P3 red must exceed 1.2 linear sRGB: {p3_red:?}");
        assert!(p3_red[1] < -0.04, "Display P3 red green channel must be negative: {p3_red:?}");
    }
    #[test]
    fn srgb_linear_matches_reference_formula_bit_for_bit() {
        let reference = |x: f32| if x <= 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) };
        for v in 0..=255u8 {
            let x = v as f32 / 255.0;
            assert_eq!(linear(x, Transfer::Srgb).to_bits(), reference(x).to_bits(), "byte {v}");
        }
        for x in [-0.5, -0.0, 0.0, 0.04044, 0.04045, 0.04046, 0.5, 1.0, 1.5] {
            assert_eq!(linear(x, Transfer::Srgb).to_bits(), reference(x).to_bits(), "float {x}");
        }
    }
    #[test]
    fn revision_and_stamp_track_surface_mutations_without_holding_frames() {
        let a = NativeSurface::new();
        let b = NativeSurface::new();
        assert_ne!(a.revision(), b.revision(), "distinct surfaces start with distinct revisions");
        assert_eq!(a.revision(), a.clone().revision(), "clones share revision");

        let r0 = a.revision();
        a.clear();
        assert_eq!(a.revision(), r0, "clearing an empty surface does not bump revision");
        a.set_mirrored(false);
        assert_eq!(a.revision(), r0, "redundant set_mirrored(false) does not bump revision");

        a.push_bytes(synthetic(16, 16, 0), 1).unwrap();
        let r1 = a.revision();
        assert!(r1 > r0, "push_bytes bumps revision");

        a.set_mirrored(true);
        let r2 = a.revision();
        assert!(r2 > r1, "set_mirrored(true) bumps revision");
        a.set_mirrored(true);
        assert_eq!(a.revision(), r2, "redundant set_mirrored(true) keeps revision");

        a.clear();
        let r3 = a.revision();
        assert!(r3 > r2, "clear on a populated surface bumps revision");
        a.clear();
        assert_eq!(a.revision(), r3, "second clear while empty keeps revision");

        a.push_bytes(synthetic(16, 16, 0), 1).unwrap();
        let r4 = a.revision();
        assert!(r4 > r3, "re-pushing gets a fresh monotonic revision");

        let base = SurfaceDraw {
            surface: a.clone(),
            fit: SurfaceFit::Fit,
            place: SurfacePlace::CENTRED,
            filter: ImageFilter::Linear,
            before_instance: 3,
            rect: [0.0, 0.0, 100.0, 50.0],
            radii: [0.0; 4],
            clip: [0.0, 0.0, 100.0, 50.0],
            fade: [0; 4],
            opacity: 1.0,
        };
        let s0 = base.stamp();
        assert_eq!(s0, base.stamp());

        let mut neg_zero = base.clone();
        neg_zero.rect[0] = -0.0;
        assert_ne!(s0, neg_zero.stamp(), "stamp compares f32 fields bit-for-bit");

        let anchored = base.clone().with_place(SurfacePlace::anchored(place::Align::Start, place::Align::End));
        assert_ne!(s0, anchored.stamp(), "anchor-only change changes stamp");

        let unscaled = base.clone().with_place(SurfacePlace::CENTRED.with_unscaled(true));
        assert_ne!(s0, unscaled.stamp(), "unscaled-only change changes stamp");
        assert_ne!(anchored.stamp(), unscaled.stamp(), "distinct place values produce distinct stamps");

        assert_eq!(base.filter, ImageFilter::Linear);
        assert_eq!(base.image_filter(), ImageFilter::Linear);
        let nearest = base.clone().with_image_filter(ImageFilter::Nearest);
        assert_eq!(nearest.filter, ImageFilter::Nearest);
        assert_eq!(nearest.image_filter(), ImageFilter::Nearest);
        assert_ne!(s0, nearest.stamp(), "filter-only change changes stamp");

        // Cloning the handle out of a customized draw never inherits per-draw place or filter.
        let fresh = SurfaceDraw::new(nearest.surface.clone(), [0.0, 0.0, 100.0, 50.0]);
        assert_eq!(fresh.surface.key(), a.key());
        assert_eq!(fresh.place, SurfacePlace::CENTRED);
        assert_eq!(fresh.filter, ImageFilter::Linear);
        assert_eq!(fresh.fit, SurfaceFit::Fit);
        assert_eq!(fresh.clip, NO_CLIP);
        assert_eq!(fresh.opacity, 1.0);

        // Two draws sharing one NativeSurface keep independent per-draw state while tracking pushes.
        let sibling_a = SurfaceDraw::new(a.clone(), [0.0, 0.0, 40.0, 20.0]);
        let sibling_b = SurfaceDraw {
            fit: SurfaceFit::Fill,
            place: SurfacePlace::anchored(place::Align::End, place::Align::Start).with_unscaled(true),
            filter: ImageFilter::Nearest,
            clip: [4.0, 2.0, 36.0, 18.0],
            opacity: 0.4,
            ..SurfaceDraw::new(a.clone(), [40.0, 0.0, 40.0, 20.0])
        };
        assert_eq!(sibling_a.surface.key(), sibling_b.surface.key());
        assert_ne!(sibling_a.stamp(), sibling_b.stamp());
        let (sa0, sb0) = (sibling_a.stamp(), sibling_b.stamp());

        a.push_bytes(synthetic(16, 16, 1), 2).unwrap();
        assert_ne!(s0, base.stamp(), "push_bytes changes stamp");
        assert_ne!(sa0, sibling_a.stamp(), "push_bytes invalidates first shared draw");
        assert_ne!(sb0, sibling_b.stamp(), "push_bytes invalidates second shared draw");
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn native_surface_and_surface_draw_layout_sizes() {
        use std::mem::{align_of, size_of};
        assert_eq!(size_of::<NativeSurface>(), 8);
        assert_eq!(align_of::<NativeSurface>(), 8);
        assert_eq!(size_of::<Option<NativeSurface>>(), 8);
        assert_eq!(align_of::<Option<NativeSurface>>(), 8);
        assert_eq!(size_of::<SurfaceDraw>(), 88);
        assert_eq!(align_of::<SurfaceDraw>(), 8);
        assert_eq!(size_of::<SurfaceStamp>(), 88);
        assert_eq!(align_of::<SurfaceStamp>(), 8);
    }
}
