use super::super::display::{CropRect, DisplayGeometry, Flip, Rotation, SampleAspect};
use super::super::FrameError;
use super::{FrameMemory, FrameMeta, FrameStorageKind, VideoFrame};
use crate::clock::{FrameIndex, RationalTime};
use crate::native_surface::{ColorInfo, Format, Frame, NativeSurface, Orient, Source};
use std::fmt;
use std::sync::Arc;

/// Builder for attaching normalized [`DisplayGeometry`], timeline metadata, and a one-shot
/// release / pool-return hook before freezing a [`VideoFrame`].
///
/// If dropped without calling [`Self::build`], backing buffers drop strictly before any installed
/// [`Self::on_release`] callback runs.
pub struct VideoFrameBuilder {
    pub(super) frame: Frame,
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
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let premultiplied_alpha = matches!(format, Format::Bgra | Format::Rgba16Float)
            && matches!(&source, Source::PixelBuffer(b) if b.is_premultiplied_alpha());
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        let premultiplied_alpha = false;
        Self {
            id,
            source,
            size,
            format,
            color,
            hdr_peak_nits,
            premultiplied_alpha,
            orient,
            meta,
            release: None,
            recycler: None,
            plane0_stride: None,
        }
    }
}

pub(crate) const fn validate_biplanar(format: Format, size: [u32; 2]) -> Result<(), FrameError> {
    if format.biplanar_bpc().is_some() && (!size[0].is_multiple_of(2) || !size[1].is_multiple_of(2))
    {
        return Err(FrameError::OddBiplanarDimensions { format, size });
    }
    Ok(())
}
