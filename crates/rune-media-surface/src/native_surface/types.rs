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

/// GPU import path used for a [`NativeSurface`](super::NativeSurface)'s most recently imported
/// frame.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SurfaceImportPath {
    /// Sampled directly in place from the producer's GPU buffer with no intermediate copy or blit.
    Direct,
    /// Copied on the GPU into a Rune-owned pooled texture.
    Copy,
    /// Converted or blitted on the GPU into a Rune-owned pooled RGB texture (for example an
    /// Android `VkSamplerYcbcrConversion` fullscreen blit fallback).
    Blit,
    /// Uploaded from CPU memory ([`ByteFrame`] / [`MappedByteFrame`](super::MappedByteFrame)).
    CpuUpload,
}

#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Bgra,
    /// 8-bit single-plane opaque RGBX (`[R, G, B, X]` bytes in memory, 4 bytes/pixel).
    /// The unused `X` byte is ignored and forced opaque (`255` / `1.0`) on upload.
    Rgbx,
    /// 8-bit single-plane opaque BGRX (`[B, G, R, X]` bytes in memory, 4 bytes/pixel).
    /// The unused `X` byte is ignored and forced opaque (`255` / `1.0`) on upload.
    Bgrx,
    Rgba16Float,
    Nv12Video,
    Nv12Full,
    /// 10-bit 4:2:0 biplanar video range (CoreVideo `'x420'`, P010 left-aligned in `u16` high 10 bits).
    P010Video,
    /// 10-bit 4:2:0 biplanar full range (CoreVideo `'xf20'`, P010 left-aligned in `u16` high 10 bits).
    P010Full,
    /// 8-bit 4:4:4 packed YCbCr video range (`[V, U, Y, A]` bytes in memory / `0xAAYYUUVV` LE,
    /// `DXGI_FORMAT_AYUV`, `DRM_FORMAT_XYUV8888`). Alpha is ignored and rendered opaque.
    AyuvVideo,
    /// 8-bit 4:4:4 packed YCbCr full range (`[V, U, Y, A]` bytes in memory / `0xAAYYUUVV` LE,
    /// `DXGI_FORMAT_AYUV`, `DRM_FORMAT_XYUV8888`). Alpha is ignored and rendered opaque.
    AyuvFull,
    /// 10-bit 4:4:4 packed YCbCr video range (little-endian `u32`: bits `0..10` U/Cb, `10..20` Y,
    /// `20..30` V/Cr, `30..32` A; `DXGI_FORMAT_Y410`, `DRM_FORMAT_XVYU2101010`). Alpha is ignored.
    Y410Video,
    /// 10-bit 4:4:4 packed YCbCr full range (little-endian `u32`: bits `0..10` U/Cb, `10..20` Y,
    /// `20..30` V/Cr, `30..32` A; `DXGI_FORMAT_Y410`, `DRM_FORMAT_XVYU2101010`). Alpha is ignored.
    Y410Full,
}

impl Format {
    pub(crate) const fn packed_bpp(self) -> Option<usize> {
        match self {
            Self::Bgra
            | Self::Rgbx
            | Self::Bgrx
            | Self::AyuvVideo
            | Self::AyuvFull
            | Self::Y410Video
            | Self::Y410Full => Some(4),
            Self::Rgba16Float => Some(8),
            Self::Nv12Video | Self::Nv12Full | Self::P010Video | Self::P010Full => None,
        }
    }

    /// Bytes per sample component for 4:2:0 biplanar formats (`1` for NV12, `2` for P010), or
    /// `None` for single-plane packed formats.
    pub(crate) const fn biplanar_bpc(self) -> Option<usize> {
        match self {
            Self::Bgra
            | Self::Rgbx
            | Self::Bgrx
            | Self::Rgba16Float
            | Self::AyuvVideo
            | Self::AyuvFull
            | Self::Y410Video
            | Self::Y410Full => None,
            Self::Nv12Video | Self::Nv12Full => Some(1),
            Self::P010Video | Self::P010Full => Some(2),
        }
    }

    /// Format selector encoded into `video.wgsl`'s `u.color.x` uniform.
    pub(crate) const fn shader_code(self) -> u32 {
        match self {
            Self::Bgra | Self::Rgbx | Self::Bgrx | Self::Rgba16Float => 0,
            Self::Nv12Video => 1,
            Self::Nv12Full => 2,
            Self::P010Video => 3,
            Self::P010Full => 4,
            Self::AyuvVideo => 5,
            Self::AyuvFull => 6,
            Self::Y410Video => 7,
            Self::Y410Full => 8,
        }
    }

    /// Tightly packed plane 0 row length in bytes for `width` pixels (`width * bpp` for
    /// single-plane packed formats, `width * bpc` for 4:2:0 biplanar luma), or `None` on overflow.
    pub(crate) const fn plane0_row_bytes(self, width: u32) -> Option<usize> {
        let elem = match self {
            Self::Bgra
            | Self::Rgbx
            | Self::Bgrx
            | Self::AyuvVideo
            | Self::AyuvFull
            | Self::Y410Video
            | Self::Y410Full => 4,
            Self::Rgba16Float => 8,
            Self::Nv12Video | Self::Nv12Full => 1,
            Self::P010Video | Self::P010Full => 2,
        };
        (width as usize).checked_mul(elem)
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

    /// Pairs this frame and its delta metadata with an explicit row stride in bytes
    /// (`stride_bytes >= width * bytes_per_pixel`) for single-plane packed formats.
    #[inline]
    pub fn with_stride_bytes(self, stride_bytes: usize) -> StridedByteFrame {
        StridedByteFrame {
            frame: self.frame,
            stride_bytes,
            delta: self.delta,
        }
    }
}

/// Owned single-plane packed [`ByteFrame`] paired with an explicit row stride in bytes
/// (`stride_bytes >= width * bytes_per_pixel`) and optional incremental [`ByteFrameDelta`]
/// metadata, keeping [`ByteFrame`]'s 5-field exhaustive literal layout untouched.
///
/// Construct with [`StridedByteFrame::new`] or [`ByteFrame::with_stride_bytes`] and submit via
/// [`NativeSurface::push_strided_bytes`](super::NativeSurface::push_strided_bytes) or
/// [`NativeSurface::push_strided_bytes_with_recycler`](super::NativeSurface::push_strided_bytes_with_recycler).
#[non_exhaustive]
pub struct StridedByteFrame {
    pub frame: ByteFrame,
    pub stride_bytes: usize,
    pub delta: ByteFrameDelta,
}

impl StridedByteFrame {
    /// Pairs a single-plane packed [`ByteFrame`] with an explicit row stride in bytes.
    #[inline]
    pub const fn new(frame: ByteFrame, stride_bytes: usize) -> Self {
        Self {
            frame,
            stride_bytes,
            delta: ByteFrameDelta {
                dirty_rects: None,
                predecessor_frame_id: None,
            },
        }
    }

    /// Attaches incremental [`ByteFrameDelta`] metadata for sub-rectangle upload.
    #[inline]
    pub fn with_delta(mut self, delta: ByteFrameDelta) -> Self {
        self.delta = delta;
        self
    }

    /// Attaches changed buffer-space sub-rectangles (`[x, y, width, height]`).
    #[inline]
    pub fn with_dirty_rects(mut self, dirty_rects: impl Into<Arc<[[u32; 4]]>>) -> Self {
        self.delta = self.delta.with_dirty_rects(dirty_rects);
        self
    }

    /// Attaches the `predecessor_frame_id` its dirty rectangles update.
    #[inline]
    pub fn with_predecessor_frame_id(mut self, predecessor_frame_id: u64) -> Self {
        self.delta.predecessor_frame_id = Some(predecessor_frame_id);
        self
    }

    /// Splits into `(frame, stride_bytes, delta)`.
    #[inline]
    pub fn into_parts(self) -> (ByteFrame, usize, ByteFrameDelta) {
        (self.frame, self.stride_bytes, self.delta)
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

    /// Pairs this single-plane packed frame with an explicit row stride in bytes
    /// (`stride_bytes >= width * bytes_per_pixel`).
    #[inline]
    pub const fn with_stride_bytes(self, stride_bytes: usize) -> StridedByteFrame {
        StridedByteFrame::new(self, stride_bytes)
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
    MappedBytes(super::mapped::MappedByteFrame),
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
    /// True when RGB channels are already premultiplied by alpha in their encoded transfer space.
    pub(crate) premultiplied_alpha: bool,
    pub orient: Orient,
    pub(crate) meta: crate::frame::FrameMeta,
    pub(crate) release: Option<Arc<release::ReleaseGuard>>,
    pub(crate) recycler: Option<Arc<dyn PlaneRecycler>>,
    /// Explicit plane 0 row stride in bytes for single-plane packed `Source::Bytes` frames
    /// (`None` means tightly packed `width * bytes_per_pixel`).
    pub(crate) plane0_stride: Option<std::num::NonZeroUsize>,
}

impl Frame {
    /// Returns `true` when this frame wraps CPU-readable bytes (`Source::Bytes` or
    /// `Source::MappedBytes`).
    #[inline]
    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-surface")), allow(dead_code))]
    pub(crate) fn is_byte_source(&self) -> bool {
        matches!(self.source, Source::Bytes(_) | Source::MappedBytes(_))
    }

    /// Borrows plane slices and per-plane row strides for CPU-backed frames.
    #[inline]
    pub(crate) fn byte_planes(&self) -> Option<super::mapped::BytePlanesRef<'_>> {
        match &self.source {
            Source::Bytes(b) => Some(super::mapped::BytePlanesRef::from_byte_frame(
                b,
                self.plane0_stride_bytes(),
            )),
            Source::MappedBytes(m) => Some(m.as_planes_ref()),
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }

    /// Returns the explicit plane 0 row stride in bytes, or `None` for tightly packed frames.
    #[inline]
    pub(crate) fn plane0_stride_bytes(&self) -> Option<usize> {
        self.plane0_stride.map(std::num::NonZeroUsize::get)
    }

    /// Returns plane 0's row stride in bytes for a `Source::Bytes` frame, falling back to its
    /// tightly packed row length when no explicit stride was supplied.
    #[inline]
    pub(crate) fn effective_plane0_stride_bytes(&self, bytes: &ByteFrame) -> Option<usize> {
        self.plane0_stride_bytes()
            .or_else(|| bytes.format.plane0_row_bytes(bytes.width))
    }

    /// Returns `true` when a `Source::Bytes` frame has no padded row stride and exact tightly
    /// packed plane lengths (matching `ByteFrame`'s packed contract).
    #[inline]
    pub(crate) fn is_tightly_packed_bytes(&self, bytes: &ByteFrame) -> bool {
        let Some(stride) = self.plane0_stride_bytes() else {
            return true;
        };
        let Some(row_bytes) = bytes
            .format
            .packed_bpp()
            .and_then(|bpp| (bytes.width as usize).checked_mul(bpp))
        else {
            return false;
        };
        let Some(packed_len) = row_bytes.checked_mul(bytes.height as usize) else {
            return false;
        };
        stride == row_bytes && bytes.planes[0].len() == packed_len && bytes.planes[1].is_empty()
    }
}

pub(crate) fn validate_byte_frame(frame: &ByteFrame) -> Result<(), String> {
    let size = [frame.width, frame.height];
    super::gpu_frame::validate_gpu_size(size)?;
    super::gpu_frame::validate_biplanar_size(frame.format, size)?;
    let sizes = frame
        .format
        .plane_byte_sizes(size[0] as usize, size[1] as usize);
    if frame.planes[0].len() != sizes[0] || frame.planes[1].len() != sizes[1] {
        return Err("video plane length does not match dimensions".into());
    }
    Ok(())
}

/// Computes the minimum plane 0 byte length `(height - 1) * stride_bytes + width * bpp` for a
/// non-empty `width × height` single-plane packed image, rejecting undersized strides and overflow.
pub(crate) fn checked_strided_plane_len(
    width: u32,
    height: u32,
    bpp: usize,
    stride_bytes: usize,
) -> Result<usize, String> {
    if width == 0 || height == 0 || bpp == 0 {
        return Err("video size must be 1..16384".into());
    }
    let row_bytes = (width as usize)
        .checked_mul(bpp)
        .ok_or_else(|| "video row byte length overflow".to_string())?;
    if stride_bytes < row_bytes {
        return Err("video row stride is smaller than packed row width".into());
    }
    (height as usize - 1)
        .checked_mul(stride_bytes)
        .and_then(|v| v.checked_add(row_bytes))
        .ok_or_else(|| "video plane byte length overflow".to_string())
}

pub(crate) fn validate_strided_byte_frame(
    frame: &ByteFrame,
    stride_bytes: usize,
) -> Result<usize, String> {
    super::gpu_frame::validate_gpu_size([frame.width, frame.height])?;
    let Some(bpp) = frame.format.packed_bpp() else {
        return Err("strided byte frames require a single-plane packed format".into());
    };
    if !frame.planes[1].is_empty() {
        return Err("video plane length does not match dimensions".into());
    }
    let required = checked_strided_plane_len(frame.width, frame.height, bpp, stride_bytes)?;
    if frame.planes[0].len() < required {
        return Err("video plane length does not match dimensions".into());
    }
    Ok(required)
}

impl super::NativeSurface {
    fn push_strided_bytes_inner(
        &self,
        strided: StridedByteFrame,
        frame_id: u64,
        orient: Orient,
        recycler: Option<Arc<dyn PlaneRecycler>>,
    ) -> Result<(), String> {
        let delta = (!strided.delta.is_none()).then_some(strided.delta);
        self.push_bytes_inner(
            strided.frame,
            Some(strided.stride_bytes),
            delta,
            frame_id,
            orient,
            None,
            recycler,
        )
    }

    /// Pushes a single-plane packed [`StridedByteFrame`] whose rows are separated by
    /// `frame.stride_bytes` (`>= width * bytes_per_pixel`).
    ///
    /// Rejects zero or oversized dimensions, biplanar formats, non-empty `planes[1]`,
    /// `stride_bytes < width * bytes_per_pixel`, arithmetic overflow, and buffers shorter than
    /// `(height - 1) * stride_bytes + width * bytes_per_pixel`.
    pub fn push_strided_bytes(
        &self,
        frame: StridedByteFrame,
        frame_id: u64,
    ) -> Result<(), String> {
        self.push_strided_bytes_inner(frame, frame_id, Orient::UP, None)
    }

    /// Like [`Self::push_strided_bytes`], turning or flipping the frame with `orient` while
    /// sampling. Placement uses `orient.upright([frame.frame.width, frame.frame.height])`.
    pub fn push_strided_bytes_oriented(
        &self,
        frame: StridedByteFrame,
        frame_id: u64,
        orient: Orient,
    ) -> Result<(), String> {
        self.push_strided_bytes_inner(frame, frame_id, orient, None)
    }

    /// Like [`Self::push_strided_bytes`], returning `frame.frame.planes` to `recycler` once the
    /// last internal handle to the published frame drops, or immediately if validation rejects it.
    /// `recycle` runs outside the surface mailbox lock and may be invoked from any thread.
    pub fn push_strided_bytes_with_recycler(
        &self,
        frame: StridedByteFrame,
        frame_id: u64,
        recycler: Arc<dyn PlaneRecycler>,
    ) -> Result<(), String> {
        self.push_strided_bytes_inner(frame, frame_id, Orient::UP, Some(recycler))
    }

    /// Like [`Self::push_strided_bytes_with_recycler`], turning or flipping the frame with
    /// `orient` while sampling. Returns `frame.frame.planes` to `recycler` immediately if
    /// `orient` or buffer validation rejects the frame.
    pub fn push_strided_bytes_oriented_with_recycler(
        &self,
        frame: StridedByteFrame,
        frame_id: u64,
        orient: Orient,
        recycler: Arc<dyn PlaneRecycler>,
    ) -> Result<(), String> {
        self.push_strided_bytes_inner(frame, frame_id, orient, Some(recycler))
    }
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

    /// Returns the CoreVideo pixel buffer when this frame wraps [`Source::PixelBuffer`].
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    #[doc(hidden)]
    pub fn pixel_buffer(&self) -> Option<&macos::PixelBuffer> {
        if let Source::PixelBuffer(buffer) = &self.source { Some(buffer) } else { None }
    }

    /// Returns whether this frame's RGB channels are premultiplied by alpha.
    #[doc(hidden)]
    pub fn is_premultiplied_alpha(&self) -> bool {
        self.premultiplied_alpha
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
