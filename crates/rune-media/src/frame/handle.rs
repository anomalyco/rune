//! Deterministic, reference-counted [`VideoFrame`] handles unifying CPU (`ByteFrame`) and GPU
//! (`GpuFrame`) frame storage with guaranteed one-shot release / pool-return hooks.

use super::display::{CropRect, DisplayGeometry, Flip, Rotation, SampleAspect, validate_coded_size};
use super::FrameError;
use crate::clock::{FrameIndex, RationalTime};
use crate::native_surface::{
    ByteFrame, ColorInfo, Format, Frame, GpuFrame, NativeSurface, Orient, Source,
};
use std::fmt;
use std::sync::{Arc, Weak};

/// Backing storage class of a [`VideoFrame`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FrameStorageKind {
    /// CPU memory (`ByteFrame` plane buffers).
    Cpu,
    /// Platform GPU surface (`IOSurface`, D3D11/D3D12 shared texture, Vulkan dmabuf,
    /// `AHardwareBuffer`, hardware decoder output, or WebGPU external frame).
    Gpu,
}

/// Resident CPU and GPU byte footprint attributed to a [`VideoFrame`] or cache pool.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FrameMemory {
    /// Resident CPU memory bytes (for example packed plane buffers).
    pub cpu_bytes: u64,
    /// Resident GPU memory bytes (for example imported/decoded video surfaces).
    pub gpu_bytes: u64,
}

impl FrameMemory {
    /// Zero footprint (`0` CPU bytes, `0` GPU bytes).
    pub const ZERO: Self = Self { cpu_bytes: 0, gpu_bytes: 0 };

    /// Creates a CPU-only footprint.
    #[must_use]
    pub const fn cpu(cpu_bytes: u64) -> Self {
        Self { cpu_bytes, gpu_bytes: 0 }
    }

    /// Creates a GPU-only footprint.
    #[must_use]
    pub const fn gpu(gpu_bytes: u64) -> Self {
        Self { cpu_bytes: 0, gpu_bytes }
    }

    /// Creates a combined CPU + GPU footprint.
    #[must_use]
    pub const fn new(cpu_bytes: u64, gpu_bytes: u64) -> Self {
        Self { cpu_bytes, gpu_bytes }
    }

    /// Total resident bytes (`cpu_bytes + gpu_bytes`, saturating).
    #[must_use]
    pub const fn total_bytes(self) -> u64 {
        self.cpu_bytes.saturating_add(self.gpu_bytes)
    }

    /// Returns `true` when both CPU and GPU footprints are zero.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.cpu_bytes == 0 && self.gpu_bytes == 0
    }

    /// Component-wise saturating addition.
    #[must_use]
    pub const fn saturating_add(self, rhs: Self) -> Self {
        Self {
            cpu_bytes: self.cpu_bytes.saturating_add(rhs.cpu_bytes),
            gpu_bytes: self.gpu_bytes.saturating_add(rhs.gpu_bytes),
        }
    }

    /// Component-wise saturating subtraction.
    #[must_use]
    pub const fn saturating_sub(self, rhs: Self) -> Self {
        Self {
            cpu_bytes: self.cpu_bytes.saturating_sub(rhs.cpu_bytes),
            gpu_bytes: self.gpu_bytes.saturating_sub(rhs.gpu_bytes),
        }
    }
}

/// Internal per-frame metadata carried on [`Frame`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FrameMeta {
    pub(crate) display: DisplayGeometry,
    pub(crate) stream_id: u64,
    pub(crate) frame_index: Option<FrameIndex>,
    pub(crate) pts: Option<RationalTime>,
    pub(crate) duration: Option<RationalTime>,
    pub(crate) memory: FrameMemory,
    pub(crate) storage: FrameStorageKind,
}

impl FrameMeta {
    pub(crate) const fn for_source(
        coded_size: [u32; 2],
        format: Format,
        orient: Orient,
        storage: FrameStorageKind,
    ) -> Self {
        let bytes = estimate_frame_bytes(format, coded_size);
        let memory = match storage {
            FrameStorageKind::Cpu => FrameMemory::cpu(bytes),
            FrameStorageKind::Gpu => FrameMemory::gpu(bytes),
        };
        Self {
            display: DisplayGeometry::uncropped_unchecked(coded_size, orient),
            stream_id: 0,
            frame_index: None,
            pts: None,
            duration: None,
            memory,
            storage,
        }
    }
}

/// Computes the packed/biplanar resident byte size for `format` at `coded_size` in `u64`
/// (overflow-safe on 32-bit targets).
pub(crate) const fn estimate_frame_bytes(format: Format, [width, height]: [u32; 2]) -> u64 {
    let pixels = (width as u64).saturating_mul(height as u64);
    match format {
        Format::Bgra => pixels.saturating_mul(4),
        Format::Rgba16Float => pixels.saturating_mul(8),
        Format::Nv12Video | Format::Nv12Full => pixels.saturating_add(pixels / 2),
        Format::P010Video | Format::P010Full => pixels.saturating_mul(3),
    }
}

/// Deterministic, reference-counted handle to a decoded video frame (CPU or GPU backed).
///
/// Cloning is O(1) (`Arc` increment) and safe to hand across decoder worker threads, scrubbing
/// caches ([`super::FrameRingCache`]), and multiple [`NativeSurface`] viewports without copying
/// pixel planes or duplicating GPU handles.
///
/// Any release / pool-return callback installed via [`VideoFrameBuilder::on_release`] (or on the
/// wrapped [`GpuFrame`]) runs **strictly once** when the **last** strong reference — across all
/// `VideoFrame` clones, [`NativeSurface`] mailboxes, and in-flight GPU submissions — drops,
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
                orient: Orient::UP,
                meta,
                release: None,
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

    /// Current strong reference count across all clones, [`NativeSurface`] slots, and in-flight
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

    /// Borrows the underlying CPU [`ByteFrame`] when [`Self::storage_kind`] is
    /// [`FrameStorageKind::Cpu`], or `None` for GPU-backed frames.
    #[must_use]
    pub fn as_bytes(&self) -> Option<&ByteFrame> {
        match &self.frame.source {
            Source::Bytes(bytes) => Some(bytes),
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }
}

/// Builder for attaching normalized [`DisplayGeometry`], timeline metadata, and a one-shot
/// release / pool-return hook before freezing a [`VideoFrame`].
///
/// If dropped without calling [`Self::build`], backing buffers drop strictly before any installed
/// [`Self::on_release`] callback runs.
pub struct VideoFrameBuilder {
    frame: Frame,
}

impl fmt::Debug for VideoFrameBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VideoFrameBuilder")
            .field("id", &self.frame.id)
            .field("display", &self.frame.meta.display)
            .field("format", &self.frame.format)
            .field("storage", &self.frame.meta.storage)
            .field("memory", &self.frame.meta.memory)
            .field("has_release", &self.frame.release.is_some())
            .finish()
    }
}

impl VideoFrameBuilder {
    /// Replaces the entire [`DisplayGeometry`], verifying that `display.coded_size()` matches the
    /// backing frame's coded dimensions.
    pub fn display_geometry(mut self, display: DisplayGeometry) -> Result<Self, FrameError> {
        if display.coded_size() != self.frame.size {
            return Err(FrameError::CodedSizeMismatch {
                frame_size: self.frame.size,
                geometry_size: display.coded_size(),
            });
        }
        self.frame.orient = display.orient();
        self.frame.meta.display = display;
        Ok(self)
    }

    /// Sets the clean-aperture [`CropRect`] in coded buffer pixels.
    pub fn crop(mut self, crop: CropRect) -> Result<Self, FrameError> {
        self.frame.meta.display = self.frame.meta.display.with_crop(crop)?;
        Ok(self)
    }

    /// Sets the clean-aperture crop by trimming `(left, top, right, bottom)` pixels from the coded
    /// buffer.
    pub fn crop_insets(
        mut self,
        left: u32,
        top: u32,
        right: u32,
        bottom: u32,
    ) -> Result<Self, FrameError> {
        self.frame.meta.display =
            self.frame.meta.display.with_crop_insets(left, top, right, bottom)?;
        Ok(self)
    }

    /// Sets the pixel sample aspect ratio (`SAR`).
    #[must_use]
    pub const fn sample_aspect(mut self, sar: SampleAspect) -> Self {
        self.frame.meta.display = self.frame.meta.display.with_sar(sar);
        self
    }

    /// Sets the normalized quarter-turn rotation/flip [`Orient`].
    pub fn orient(mut self, orient: Orient) -> Result<Self, FrameError> {
        self.frame.meta.display = self.frame.meta.display.with_orient(orient)?;
        self.frame.orient = orient;
        Ok(self)
    }

    /// Sets a clockwise quarter-turn [`Rotation`] (with no flip).
    #[must_use]
    pub const fn rotation(mut self, rotation: Rotation) -> Self {
        self.frame.meta.display = self.frame.meta.display.with_rotation(rotation);
        self.frame.orient = rotation.to_orient();
        self
    }

    /// Sets a normalized clockwise [`Rotation`] combined with an upright-space [`Flip`].
    #[must_use]
    pub const fn rotation_and_flip(mut self, rotation: Rotation, flip: Flip) -> Self {
        self.frame.meta.display = self.frame.meta.display.with_rotation_and_flip(rotation, flip);
        self.frame.orient = rotation.with_flip(flip);
        self
    }

    /// Normalizes a 2x2 container display matrix (`a, b, c, d`, e.g. QuickTime `tkhd` /
    /// AVFoundation `preferredTransform`) into the frame's [`Orient`].
    #[must_use]
    pub fn display_transform(mut self, a: f64, b: f64, c: f64, d: f64) -> Self {
        self.frame.meta.display = self.frame.meta.display.with_transform(a, b, c, d);
        self.frame.orient = self.frame.meta.display.orient();
        self
    }

    /// Sets an explicit HDR content peak luminance in `cd/m²` (nits).
    #[must_use]
    pub fn hdr_peak_nits(mut self, peak_nits: f32) -> Self {
        self.frame.hdr_peak_nits = Some(crate::native_surface::sanitize_peak_nits(peak_nits));
        self
    }

    /// Tags the frame with a caller-defined stream/clip identifier.
    #[must_use]
    pub const fn stream_id(mut self, stream_id: u64) -> Self {
        self.frame.meta.stream_id = stream_id;
        self
    }

    /// Tags the frame with an exact integer [`FrameIndex`].
    #[must_use]
    pub const fn frame_index(mut self, index: FrameIndex) -> Self {
        self.frame.meta.frame_index = Some(index);
        self
    }

    /// Tags the frame with an exact rational presentation timestamp.
    #[must_use]
    pub const fn pts(mut self, pts: RationalTime) -> Self {
        self.frame.meta.pts = Some(pts);
        self
    }

    /// Tags the frame with an exact rational duration.
    #[must_use]
    pub const fn duration(mut self, duration: RationalTime) -> Self {
        self.frame.meta.duration = Some(duration);
        self
    }

    /// Overrides the attributed resident [`FrameMemory`] footprint used by budget-enforcing caches
    /// (for example when wrapping externally allocated surfaces or compressed tiles).
    #[must_use]
    pub const fn resident_memory(mut self, memory: FrameMemory) -> Self {
        self.frame.meta.memory = memory;
        self
    }

    /// Registers a one-shot release / pool-return callback that runs strictly once when the last
    /// strong reference to this frame drops (after backing CPU/GPU buffers are dropped).
    ///
    /// Chaining `.on_release(a).on_release(b)` disarms `a` without running it and installs `b`.
    /// Any panic inside `f` is caught so it cannot unwind across GPU completion callbacks or
    /// destructors.
    #[must_use]
    pub fn on_release(mut self, f: impl FnOnce() + Send + 'static) -> Self {
        crate::native_surface::replace_release(&mut self.frame.release, f);
        self
    }

    /// Freezes the builder into an immutable, cheaply cloneable [`VideoFrame`].
    #[must_use]
    pub fn build(self) -> VideoFrame {
        VideoFrame { frame: Arc::new(self.frame) }
    }
}

impl NativeSurface {
    /// Publishes a refcounted [`VideoFrame`] onto this surface without copying pixels or
    /// duplicating GPU handles, preserving its normalized [`DisplayGeometry`] and keeping any
    /// attached `on_release` hook armed until both this surface (including in-flight GPU work) and
    /// all other [`VideoFrame`] clones drop.
    pub fn push_video_frame(&self, frame: &VideoFrame) {
        self.replace_arc(frame.to_arc_frame());
    }

    /// Returns the surface's currently latched frame as a refcounted [`VideoFrame`] handle, or
    /// `None` if the surface is empty.
    #[must_use]
    pub fn latest_video_frame(&self) -> Option<VideoFrame> {
        self.latest().map(VideoFrame::from_arc_frame)
    }
}

impl Frame {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_source(
        id: u64,
        source: Source,
        size: [u32; 2],
        format: Format,
        color: ColorInfo,
        hdr_peak_nits: Option<f32>,
        orient: Orient,
        storage: FrameStorageKind,
    ) -> Self {
        let meta = FrameMeta::for_source(size, format, orient, storage);
        Self { id, source, size, format, color, hdr_peak_nits, orient, meta, release: None }
    }
}

pub(crate) const fn validate_biplanar(format: Format, size: [u32; 2]) -> Result<(), FrameError> {
    if format.biplanar_bpc().is_some() && (!size[0].is_multiple_of(2) || !size[1].is_multiple_of(2))
    {
        return Err(FrameError::OddBiplanarDimensions { format, size });
    }
    Ok(())
}