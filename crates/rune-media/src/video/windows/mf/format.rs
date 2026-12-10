//! What the reader's streams decode to: the video picture's geometry, color and orientation,
//! and the audio sample format.

use crate::native_surface::{ColorInfo, Format, Orient};

/// The first video stream's picture, as it comes out of the reader.
#[derive(Clone, Copy, Debug)]
pub(in super::super) struct Picture {
    /// The decoder's surface, which may be taller than the picture (1920 x 1088 for 1080p).
    pub coded: (u32, u32),
    /// The picture inside it: x, y, width, height, all even.
    pub crop: (u32, u32, u32, u32),
    /// Display size in pixels (pixel aspect and rotation applied).
    pub natural: (u32, u32),
    pub format: Format,
    pub color: ColorInfo,
    pub orient: Orient,
    /// Nominal seconds per frame from `MF_MT_FRAME_RATE`, when the stream reports a positive rate.
    pub frame_duration: Option<f64>,
}

impl Picture {
    /// Nominal seconds per frame, falling back to 30 fps for internal scheduling when unknown.
    pub(in super::super) fn frame(&self) -> f64 {
        self.frame_duration.unwrap_or(crate::video::DEFAULT_FRAME)
    }
}

/// The first audio stream's samples: 32-bit float, interleaved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) struct Sound {
    pub channels: u16,
    pub rate: u32,
}

/// `MF_MT_VIDEO_ROTATION`: the picture must turn this many degrees counter-clockwise to stand
/// upright. As `Orient`, which maps upright coordinates (y down) to buffer coordinates.
pub(super) fn rotation(degrees: u32) -> Orient {
    match degrees {
        90 => Orient([0, 1, -1, 0]),
        180 => Orient([-1, 0, 0, -1]),
        270 => Orient([0, -1, 1, 0]),
        _ => Orient::UP,
    }
}
