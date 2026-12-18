//! Frame descriptors, pixel/color metadata, backing source variants, and sampling orientation.

#[cfg(target_os = "android")]
use super::android;
#[cfg(target_os = "linux")]
use super::linux;
#[cfg(any(target_os = "macos", target_os = "ios"))]
use super::macos;
use super::release;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
use super::web;
#[cfg(target_os = "windows")]
use super::windows;
pub use rune_image::{ColorInfo, Matrix, Transfer};
use std::sync::Arc;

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

/// Owned incremental dirty-rectangle metadata (`[x, y, width, height]` in coded buffer pixels)
/// relative to an earlier `predecessor_frame_id` for [`ByteFrame`] sub-rectangle uploads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ByteFrameDelta {
    pub dirty_rects: Option<Arc<[[u32; 4]]>>,
    pub predecessor_frame_id: Option<u64>,
}

impl ByteFrameDelta {
    /// Creates incremental delta metadata relative to `predecessor_frame_id`.
    #[inline]
    pub fn new(predecessor_frame_id: u64, dirty_rects: impl Into<Arc<[[u32; 4]]>>) -> Self {
        Self {
            dirty_rects: Some(dirty_rects.into()),
            predecessor_frame_id: Some(predecessor_frame_id),
        }
    }

    #[inline]
    pub fn with_dirty_rects(self, dirty_rects: impl Into<Arc<[[u32; 4]]>>) -> Self {
        self.with_optional_dirty_rects(Some(dirty_rects.into()))
    }

    #[inline]
    pub fn with_optional_dirty_rects(mut self, dirty_rects: Option<Arc<[[u32; 4]]>>) -> Self {
        self.dirty_rects = dirty_rects;
        self
    }

    #[inline]
    pub fn with_predecessor_frame_id(mut self, predecessor_frame_id: u64) -> Self {
        self.predecessor_frame_id = Some(predecessor_frame_id);
        self
    }

    #[inline]
    pub fn with_optional_predecessor_frame_id(mut self, predecessor_frame_id: Option<u64>) -> Self {
        self.predecessor_frame_id = predecessor_frame_id;
        self
    }

    #[inline]
    pub fn is_none(&self) -> bool {
        self.dirty_rects.is_none() && self.predecessor_frame_id.is_none()
    }
}

/// Owned [`ByteFrame`] paired with incremental [`ByteFrameDelta`] metadata, keeping `ByteFrame`'s
/// 5-field exhaustive literal layout untouched without any global pointer registry.
pub struct DirtyByteFrame {
    pub frame: ByteFrame,
    pub delta: ByteFrameDelta,
}

impl DirtyByteFrame {
    #[inline]
    pub fn new(frame: ByteFrame, delta: ByteFrameDelta) -> Self {
        Self { frame, delta }
    }

    #[inline]
    pub fn with_dirty_rects(mut self, dirty_rects: impl Into<Arc<[[u32; 4]]>>) -> Self {
        self.delta = self.delta.with_dirty_rects(dirty_rects);
        self
    }

    #[inline]
    pub fn with_optional_dirty_rects(mut self, dirty_rects: Option<Arc<[[u32; 4]]>>) -> Self {
        self.delta = self.delta.with_optional_dirty_rects(dirty_rects);
        self
    }

    #[inline]
    pub fn with_predecessor_frame_id(mut self, predecessor_frame_id: u64) -> Self {
        self.delta.predecessor_frame_id = Some(predecessor_frame_id);
        self
    }

    #[inline]
    pub fn with_optional_predecessor_frame_id(mut self, predecessor_frame_id: Option<u64>) -> Self {
        self.delta.predecessor_frame_id = predecessor_frame_id;
        self
    }

    #[inline]
    pub fn dirty_rects(&self) -> Option<&Arc<[[u32; 4]]>> {
        self.delta.dirty_rects.as_ref()
    }

    #[inline]
    pub const fn predecessor_frame_id(&self) -> Option<u64> {
        self.delta.predecessor_frame_id
    }

    #[inline]
    pub fn into_parts(self) -> (ByteFrame, ByteFrameDelta) {
        (self.frame, self.delta)
    }
}

impl From<ByteFrame> for DirtyByteFrame {
    #[inline]
    fn from(frame: ByteFrame) -> Self {
        Self {
            frame,
            delta: ByteFrameDelta::default(),
        }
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

impl ByteFrame {
    /// Creates a packed CPU frame.
    #[inline]
    pub const fn new(
        width: u32,
        height: u32,
        format: Format,
        color: ColorInfo,
        planes: [Vec<u8>; 2],
    ) -> Self {
        Self {
            width,
            height,
            format,
            color,
            planes,
        }
    }

    /// Pairs this frame with owned [`ByteFrameDelta`] metadata for incremental sub-rectangle upload.
    #[inline]
    pub fn with_delta(self, delta: ByteFrameDelta) -> DirtyByteFrame {
        DirtyByteFrame { frame: self, delta }
    }

    /// Pairs this frame with changed buffer-space sub-rectangles (`[x, y, width, height]`).
    #[inline]
    pub fn with_dirty_rects(self, dirty_rects: impl Into<Arc<[[u32; 4]]>>) -> DirtyByteFrame {
        self.with_optional_dirty_rects(Some(dirty_rects.into()))
    }

    /// Pairs this frame with optional changed buffer-space sub-rectangles (`[x, y, width, height]`).
    #[inline]
    pub fn with_optional_dirty_rects(self, dirty_rects: Option<Arc<[[u32; 4]]>>) -> DirtyByteFrame {
        DirtyByteFrame {
            frame: self,
            delta: ByteFrameDelta {
                dirty_rects,
                predecessor_frame_id: None,
            },
        }
    }

    /// Pairs this frame with the `predecessor_frame_id` its dirty rectangles update.
    #[inline]
    pub fn with_predecessor_frame_id(self, predecessor_frame_id: u64) -> DirtyByteFrame {
        self.with_optional_predecessor_frame_id(Some(predecessor_frame_id))
    }

    /// Pairs this frame with an optional `predecessor_frame_id` for incremental sub-uploads.
    #[inline]
    pub fn with_optional_predecessor_frame_id(
        self,
        predecessor_frame_id: Option<u64>,
    ) -> DirtyByteFrame {
        DirtyByteFrame {
            frame: self,
            delta: ByteFrameDelta {
                dirty_rects: None,
                predecessor_frame_id,
            },
        }
    }
}

/// A browser `<video>` element whose current decoded frame is copied into a pooled `Rgba8Unorm`
/// texture by `SurfaceImporter` on `wasm32` when `web-video` is enabled.
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
pub(crate) struct WebVideoFrame(pub(super) web_sys::HtmlVideoElement);

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
impl WebVideoFrame {
    pub(crate) fn video(&self) -> &web_sys::HtmlVideoElement {
        &self.0
    }
}

pub(crate) enum Source {
    Bytes(ByteFrame),
    #[cfg(any(target_os = "macos", target_os = "ios"))]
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
    /// A browser external image (`VideoFrame`, `ImageBitmap`, `HTMLCanvasElement`,
    /// `OffscreenCanvas`, or `HTMLVideoElement`) copied via `Queue::copy_external_image_to_texture`.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
    WebExternal(web::WebExternalImage),
}

/// Receives owned [`ByteFrame`] plane buffers back once Rune finishes with a frame published via
/// [`NativeSurface::push_bytes_with_recycler`](super::NativeSurface::push_bytes_with_recycler).
///
/// Implementors may receive [`recycle`](Self::recycle) on any thread (for example the producer
/// thread when a newer frame replaces an unread one or validation rejects a frame, or a render /
/// GPU completion thread once the last handle to the frame drops after upload finishes). Rune
/// never holds the surface mailbox lock while calling `recycle`, and catches panics when unwinding
/// is enabled.
pub trait PlaneRecycler: Send + Sync {
    /// Returns the `[plane0, plane1]` `Vec<u8>` buffers originally passed in [`ByteFrame::planes`].
    ///
    /// Their capacities are preserved so a pool can overwrite and reuse them without reallocating.
    fn recycle(&self, planes: [Vec<u8>; 2]);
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
    pub(crate) recycler: Option<Arc<dyn PlaneRecycler>>,
}

#[cfg(target_os = "windows")]
impl Frame {
    /// Returns `true` when this frame wraps a Windows decoder-owned `DecodedPlanes` texture pair.
    #[doc(hidden)]
    pub fn is_decoded_source(&self) -> bool {
        matches!(self.source, Source::Decoded(..))
    }
}

#[cfg(any(test, feature = "test-hooks"))]
impl Frame {
    /// Returns the CPU byte buffer when this frame wraps [`Source::Bytes`].
    #[doc(hidden)]
    pub fn bytes(&self) -> Option<&ByteFrame> {
        #[allow(irrefutable_let_patterns)]
        if let Source::Bytes(bytes) = &self.source { Some(bytes) } else { None }
    }
}

/// Invokes `recycler.recycle(planes)` without allowing a panic to unwind across callers,
/// GPU completion callbacks, mailbox lock drops, or active unwinds.
pub(crate) fn recycle_planes_guarded(recycler: Arc<dyn PlaneRecycler>, planes: [Vec<u8>; 2]) {
    if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        recycler.recycle(planes);
    })) && let Err(nested) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        drop(payload);
    })) {
        std::mem::forget(nested);
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        let Some(recycler) = self.recycler.take() else {
            return;
        };
        #[allow(irrefutable_let_patterns)]
        let Source::Bytes(bytes) = &mut self.source else {
            return;
        };
        let planes = std::mem::take(&mut bytes.planes);
        recycle_planes_guarded(recycler, planes);
    }
}

/// How a frame's buffer turns into its upright picture: a quarter-turn rotation and/or flip,
/// applied while sampling without rotating the element's layout or hit-testing box. The matrix
/// maps centred upright screen coordinates (`y` down) to centred buffer coordinates:
/// `buffer = [m0 m1; m2 m3] * upright`.
///
/// Only the eight signed 2×2 permutation matrices (`is_valid`) are accepted by oriented push
/// methods. When [`Self::swaps`] is true, width and height trade places: placement (`SurfaceFit`,
/// `SurfacePlace`, and unscaled 1:1 sampling) fits `orient.upright([buf_w, buf_h])` inside the
/// element rectangle, so size the element to the upright dimensions (divided by display scale)
/// to avoid letterboxing or cropping. [`NativeSurface::set_mirrored`](super::NativeSurface::set_mirrored)
/// flips horizontally in upright (post-`orient`) image space.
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
        let unit = m.iter().all(|v| v.abs() <= 1.0)
            && m.iter()
                .zip([a, b, c, d])
                .all(|(r, v)| (r - v).abs() < 1e-3);
        let quarter = (m[0] != 0.0 && m[3] != 0.0 && m[1] == 0.0 && m[2] == 0.0)
            || (m[0] == 0.0 && m[3] == 0.0 && m[1] != 0.0 && m[2] != 0.0);
        // Orthogonal, so the inverse is the transpose: [a b; c d].
        if unit && quarter {
            Self(m.map(|v| v as i8))
        } else {
            Self::UP
        }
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

#[doc(hidden)]
pub fn validate_orient(orient: Orient) -> Result<(), String> {
    if orient.is_valid() {
        Ok(())
    } else {
        Err("video orientation must be a quarter-turn rotation or flip".into())
    }
}
