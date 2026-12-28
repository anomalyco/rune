//! Deterministic, reference-counted [`VideoFrame`] handles unifying CPU (`ByteFrame`) and GPU
//! (`GpuFrame`) frame storage with guaranteed one-shot release / pool-return hooks.

use super::display::{CropRect, DisplayGeometry, SampleAspect, validate_coded_size};
use super::FrameError;
use crate::clock::{FrameIndex, RationalTime};
use crate::native_surface::{ByteFrame, ColorInfo, Format, Frame, GpuFrame, Orient, Source};
use std::fmt;
use std::sync::{Arc, Weak};

mod builder;
mod meta;

pub use builder::VideoFrameBuilder;
pub use meta::{FrameMemory, FrameStorageKind};
use builder::validate_biplanar;
pub(crate) use meta::FrameMeta;

/// Deterministic, reference-counted handle to a decoded video frame (CPU or GPU backed).
///
/// Cloning is O(1) (`Arc` increment) and safe to hand across decoder worker threads, scrubbing
/// caches (`FrameRingCache`), and multiple [`crate::native_surface::NativeSurface`] viewports without copying
/// pixel planes or duplicating GPU handles.
///
/// Any release / pool-return callback installed via [`VideoFrameBuilder::on_release`] (or on the
/// wrapped [`GpuFrame`]) runs **strictly once** when the **last** strong reference — across all
/// `VideoFrame` clones, [`crate::native_surface::NativeSurface`] mailboxes, and in-flight GPU submissions — drops,
/// strictly after the backing CPU buffers or OS GPU handles have been released.
#[derive(Clone)]
pub struct VideoFrame {
    frame: Arc<Frame>,
}

impl fmt::Debug for VideoFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VideoFrame")
            .field("id", &self.id())
            .field("stream_id", &self.stream_id())
            .field("frame_index", &self.frame_index())
            .field("coded_size", &self.coded_size())
            .field("display_size", &self.display_size())
            .field("format", &self.format())
            .field("storage", &self.storage_kind())
            .field("memory", &self.memory())
            .field("ref_count", &self.ref_count())
            .finish()
    }
}

/// Non-owning weak handle to a [`VideoFrame`], useful for telemetry and verifying deterministic
/// release without extending frame lifetime.
#[derive(Clone, Default)]
pub struct WeakVideoFrame {
    frame: Weak<Frame>,
}

impl fmt::Debug for WeakVideoFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WeakVideoFrame")
            .field("strong_count", &self.strong_count())
            .finish()
    }
}

impl WeakVideoFrame {
    /// Upgrades to a strong [`VideoFrame`] if at least one strong handle is still live.
    #[must_use]
    pub fn upgrade(&self) -> Option<VideoFrame> {
        self.frame.upgrade().map(|frame| VideoFrame { frame })
    }

    /// Number of currently live strong references (`0` once fully released).
    #[must_use]
    pub fn strong_count(&self) -> usize {
        self.frame.strong_count()
    }

    /// Returns `true` if the backing frame is still alive.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        self.strong_count() > 0
    }
}

impl VideoFrame {
    /// Wraps a CPU [`ByteFrame`] with upright, uncropped, square-pixel display geometry.
    pub fn from_bytes(frame: ByteFrame, frame_id: u64) -> Result<Self, FrameError> {
        Ok(Self::builder_from_bytes(frame, frame_id)?.build())
    }

    /// Wraps a platform [`GpuFrame`] using its configured orientation, color, HDR peak luminance,
    /// producer fence, and release callback.
    pub fn from_gpu(frame: GpuFrame, frame_id: u64) -> Result<Self, FrameError> {
        Ok(Self::builder_from_gpu(frame, frame_id)?.build())
    }

    /// Starts building a refcounted [`VideoFrame`] from a CPU [`ByteFrame`] so callers can attach
    /// display crop, SAR, rotation/flip, timeline metadata, and a deterministic `on_release`
    /// pool-return hook before freezing the handle.
    pub fn builder_from_bytes(
        frame: ByteFrame,
        frame_id: u64,
    ) -> Result<VideoFrameBuilder, FrameError> {
        let size = [frame.width, frame.height];
        validate_coded_size(size)?;
        validate_biplanar(frame.format, size)?;
        let expected = frame.format.plane_byte_sizes(size[0] as usize, size[1] as usize);
        if frame.planes[0].len() != expected[0] {
            return Err(FrameError::PlaneLengthMismatch {
                plane: 0,
                expected: expected[0],
                actual: frame.planes[0].len(),
            });
        }
        if frame.planes[1].len() != expected[1] {
            return Err(FrameError::PlaneLengthMismatch {
                plane: 1,
                expected: expected[1],
                actual: frame.planes[1].len(),
            });
        }
        let cpu_bytes = (frame.planes[0].len() as u64).saturating_add(frame.planes[1].len() as u64);
        let mut meta = FrameMeta::for_source(size, frame.format, Orient::UP, FrameStorageKind::Cpu);
        meta.memory = FrameMemory::cpu(cpu_bytes);
        let format = frame.format;
        let color = frame.color;
        Ok(VideoFrameBuilder {
            frame: Frame {
                id: frame_id,
                source: Source::Bytes(frame),
                size,
                format,
                color,
                hdr_peak_nits: None,
                premultiplied_alpha: false,
                orient: Orient::UP,
                meta,
                release: None,
                recycler: None,
                plane0_stride: None,
            },
        })
    }

    /// Starts building a refcounted [`VideoFrame`] from a platform [`GpuFrame`].
    pub fn builder_from_gpu(
        frame: GpuFrame,
        frame_id: u64,
    ) -> Result<VideoFrameBuilder, FrameError> {
        let orient = frame.orient();
        let inner = frame.into_frame(frame_id, orient)?;
        Ok(VideoFrameBuilder { frame: inner })
    }

    pub(crate) fn from_arc_frame(frame: Arc<Frame>) -> Self {
        Self { frame }
    }

    pub(crate) fn to_arc_frame(&self) -> Arc<Frame> {
        Arc::clone(&self.frame)
    }

    /// Producer-assigned frame identifier.
    #[must_use]
    pub fn id(&self) -> u64 {
        self.frame.id
    }

    /// Caller-assigned stream/clip identifier (`0` by default).
    #[must_use]
    pub fn stream_id(&self) -> u64 {
        self.frame.meta.stream_id
    }

    /// Optional exact integer timeline/stream frame index.
    #[must_use]
    pub fn frame_index(&self) -> Option<FrameIndex> {
        self.frame.meta.frame_index
    }

    /// Optional exact rational presentation timestamp.
    #[must_use]
    pub fn pts(&self) -> Option<RationalTime> {
        self.frame.meta.pts
    }

    /// Optional exact rational frame duration.
    #[must_use]
    pub fn duration(&self) -> Option<RationalTime> {
        self.frame.meta.duration
    }

    /// Pixel format and quantization range.
    #[must_use]
    pub fn format(&self) -> Format {
        self.frame.format
    }

    /// Color matrix, transfer function, and primaries.
    #[must_use]
    pub fn color(&self) -> ColorInfo {
        self.frame.color
    }

    /// Declared HDR content peak luminance in `cd/m²` (nits), if any.
    #[must_use]
    pub fn hdr_peak_nits(&self) -> Option<f32> {
        self.frame.hdr_peak_nits
    }

    /// Normalized display geometry (coded size, crop, SAR, and orientation).
    #[must_use]
    pub fn display(&self) -> DisplayGeometry {
        self.frame.meta.display
    }

    /// Raw coded buffer dimensions `[width, height]` before crop, SAR, or rotation.
    #[must_use]
    pub fn coded_size(&self) -> [u32; 2] {
        self.frame.meta.display.coded_size()
    }

    /// Raw coded buffer width in pixels.
    #[must_use]
    pub fn coded_width(&self) -> u32 {
        self.frame.meta.display.coded_width()
    }

    /// Raw coded buffer height in pixels.
    #[must_use]
    pub fn coded_height(&self) -> u32 {
        self.frame.meta.display.coded_height()
    }

    /// Final upright display dimensions `[display_width, display_height]`.
    #[must_use]
    pub fn display_size(&self) -> [u32; 2] {
        self.frame.meta.display.display_size()
    }

    /// Final upright display width in pixels.
    #[must_use]
    pub fn display_width(&self) -> u32 {
        self.frame.meta.display.display_width()
    }

    /// Final upright display height in pixels.
    #[must_use]
    pub fn display_height(&self) -> u32 {
        self.frame.meta.display.display_height()
    }

    /// Exact upright display aspect ratio (`display_width / display_height`).
    #[must_use]
    pub fn display_aspect(&self) -> f64 {
        self.frame.meta.display.display_aspect()
    }

    /// Active clean-aperture crop rectangle in coded buffer pixels.
    #[must_use]
    pub fn crop(&self) -> CropRect {
        self.frame.meta.display.crop()
    }

    /// Normalized pixel sample aspect ratio.
    #[must_use]
    pub fn sample_aspect(&self) -> SampleAspect {
        self.frame.meta.display.sample_aspect()
    }

    /// Normalized sampling orientation matrix.
    #[must_use]
    pub fn orient(&self) -> Orient {
        self.frame.orient
    }

    /// Backing storage class (`Cpu` or `Gpu`).
    #[must_use]
    pub fn storage_kind(&self) -> FrameStorageKind {
        self.frame.meta.storage
    }

    /// Resident CPU and GPU byte footprint attributed to this frame.
    #[must_use]
    pub fn memory(&self) -> FrameMemory {
        self.frame.meta.memory
    }

    /// Total resident bytes (`cpu_bytes + gpu_bytes`).
    #[must_use]
    pub fn byte_size(&self) -> u64 {
        self.frame.meta.memory.total_bytes()
    }

    /// Current strong reference count across all clones, [`crate::native_surface::NativeSurface`] slots, and in-flight
    /// GPU submissions.
    #[must_use]
    pub fn ref_count(&self) -> usize {
        Arc::strong_count(&self.frame)
    }

    /// Current weak reference count.
    #[must_use]
    pub fn weak_count(&self) -> usize {
        Arc::weak_count(&self.frame)
    }

    /// Returns `true` when this handle is the sole strong owner.
    #[must_use]
    pub fn is_unique(&self) -> bool {
        self.ref_count() == 1
    }

    /// Returns `true` when `self` and `other` point to the exact same underlying frame.
    #[must_use]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.frame, &other.frame)
    }

    /// Creates a non-owning [`WeakVideoFrame`] observer for this frame.
    #[must_use]
    pub fn downgrade(&self) -> WeakVideoFrame {
        WeakVideoFrame { frame: Arc::downgrade(&self.frame) }
    }

    /// Borrows the underlying tightly packed CPU [`ByteFrame`] when [`Self::storage_kind`] is
    /// [`FrameStorageKind::Cpu`], or `None` for GPU-backed frames and for CPU frames published
    /// with padded rows or trailing plane 0 bytes (for example via
    /// [`crate::native_surface::NativeSurface::push_strided_bytes`]).
    ///
    /// Use [`Self::as_strided_bytes`] (or [`Self::stride_bytes`]) to inspect padded or unpadded
    /// CPU frames with their exact row stride.
    #[must_use]
    pub fn as_bytes(&self) -> Option<&ByteFrame> {
        match &self.frame.source {
            Source::Bytes(bytes) if self.frame.is_tightly_packed_bytes(bytes) => Some(bytes),
            _ => None,
        }
    }

    /// Borrows the underlying CPU [`ByteFrame`] paired with its plane 0 row stride in bytes, or
    /// `None` for GPU-backed frames.
    ///
    /// Unlike [`Self::as_bytes`], this also returns frames published with padded rows or trailing
    /// plane 0 bytes (for example via
    /// [`crate::native_surface::NativeSurface::push_strided_bytes`]). For tightly packed
    /// single-plane frames, `stride_bytes` equals `width * bytes_per_pixel`; for tightly packed
    /// 4:2:0 biplanar frames, it equals plane 0's luma row width (`width * bytes_per_component`).
    #[must_use]
    pub fn as_strided_bytes(&self) -> Option<StridedByteFrameView<'_>> {
        match &self.frame.source {
            Source::Bytes(bytes) => Some(StridedByteFrameView {
                frame: bytes,
                stride_bytes: self.frame.effective_plane0_stride_bytes(bytes)?,
            }),
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }

    /// Returns plane 0's row stride in bytes for CPU-backed frames, or `None` for GPU-backed
    /// frames.
    ///
    /// Equals the explicit `stride_bytes` for frames pushed via
    /// [`crate::native_surface::NativeSurface::push_strided_bytes`], `width * bytes_per_pixel` for
    /// tightly packed single-plane frames, and plane 0's luma row width
    /// (`width * bytes_per_component`) for tightly packed 4:2:0 biplanar frames.
    #[must_use]
    pub fn stride_bytes(&self) -> Option<usize> {
        self.frame.byte_planes().map(|planes| planes.strides[0])
    }
}

/// Borrowed view of a CPU-backed [`VideoFrame`]'s [`ByteFrame`] paired with its plane 0 row stride
/// in bytes, returned by [`VideoFrame::as_strided_bytes`].
///
/// Row `y` of plane 0 starts at byte offset `y * stride_bytes` in `frame.planes[0]` and spans
/// `width * bytes_per_pixel` bytes for single-plane packed formats (or `width * bytes_per_component`
/// for 4:2:0 biplanar luma). Trailing bytes after the final row's active pixels may be omitted or
/// contain caller padding.
#[derive(Clone, Copy)]
#[non_exhaustive]
pub struct StridedByteFrameView<'a> {
    /// Underlying CPU frame planes and metadata.
    pub frame: &'a ByteFrame,
    /// Byte distance between consecutive rows of `frame.planes[0]`.
    pub stride_bytes: usize,
}

impl<'a> StridedByteFrameView<'a> {
    /// Returns the active pixel bytes of plane 0 row `y` (excluding any trailing stride padding),
    /// or `None` if `y >= self.frame.height`.
    #[must_use]
    pub fn plane0_row(&self, y: u32) -> Option<&'a [u8]> {
        if y >= self.frame.height {
            return None;
        }
        let row_bytes = self.frame.format.plane0_row_bytes(self.frame.width)?;
        let start = (y as usize).checked_mul(self.stride_bytes)?;
        let end = start.checked_add(row_bytes)?;
        self.frame.planes[0].get(start..end)
    }
}

impl fmt::Debug for StridedByteFrameView<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StridedByteFrameView")
            .field("width", &self.frame.width)
            .field("height", &self.frame.height)
            .field("format", &self.frame.format)
            .field("stride_bytes", &self.stride_bytes)
            .field("plane_lens", &[self.frame.planes[0].len(), self.frame.planes[1].len()])
            .finish()
    }
}
