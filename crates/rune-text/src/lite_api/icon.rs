//! Static/dynamic SVG icon descriptors and animation playback metadata stubs.

use std::sync::Arc;

pub use rune_image::{
    SanitizedSvg, SvgDiagnostic, SvgDiagnosticKind, SvgLimits, admit_icon_svg, sanitize_svg,
};
use rune_motion::{AnimPlayback, PlaybackClock};

use super::atlas::GlyphQuad;
pub use super::dynicon::{
    DynamicIconCache, DynamicIconError, DynamicIconId, DynamicIconLimits, IconCacheKey, IconSource,
    OwnedIcon,
};

#[derive(Debug)]
pub struct Icon {
    pub name: &'static str,
    pub view: f32,
    pub body: &'static str,
}

impl Icon {
    pub const fn svg(name: &'static str, body: &'static str) -> Self {
        Self { name, view: 0.0, body }
    }

    pub fn view_box(&self) -> Option<[f32; 4]> {
        (self.view.is_finite() && self.view > 0.0).then_some([0.0, 0.0, self.view, self.view])
    }

    pub fn from_restricted_svg(name: impl Into<Arc<str>>, raw_svg: &str) -> Result<OwnedIcon, SvgDiagnostic> {
        OwnedIcon::from_restricted_svg(name, raw_svg)
    }

    pub fn from_restricted_svg_with_limits(
        name: impl Into<Arc<str>>,
        raw_svg: &str,
        limits: &SvgLimits,
    ) -> Result<OwnedIcon, SvgDiagnostic> {
        OwnedIcon::from_restricted_svg_with_limits(name, raw_svg, limits)
    }
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Facing {
    Upright,
    Mirrored,
}

#[doc(hidden)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IconKind {
    Mono,
    AnimatedMono,
    Color,
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AnimState {
    Moving,
    WaitingUntil(f64),
    Finished,
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct AnimatedQuad {
    pub quad: GlyphQuad,
    pub state: AnimState,
    pub changed: bool,
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct PlaybackInput {
    pub playback: AnimPlayback,
    pub clock: PlaybackClock,
    pub reduced_motion: bool,
}

impl PlaybackInput {
    #[inline]
    pub const fn auto() -> Self {
        Self { playback: AnimPlayback::AUTO, clock: PlaybackClock::new(), reduced_motion: false }
    }
}

pub fn set_icon_swap(_swap: Option<fn(&Icon) -> Option<&'static Icon>>) {}
pub fn set_icon_swap_size(_size: Option<fn(f32) -> f32>) {}
#[doc(hidden)]
pub fn swapped_size(_icon: &'static Icon, size: f32) -> f32 { size }
#[doc(hidden)]
pub fn swap_state() -> (usize, usize) { (0, 0) }
#[doc(hidden)]
pub fn swap_id() -> usize { 0 }
pub fn icon_coverage(_icon: &Icon, _px: u32) -> Vec<u8> { Vec::new() }
pub fn icon_coverage_source(_icon: &IconSource, _px: u32) -> Vec<u8> { Vec::new() }
pub fn icon_coverage_scaled(_icon: &Icon, _px: u32, _stroke_scale: f32) -> Vec<u8> { Vec::new() }
pub fn icon_coverage_placed(_icon: &Icon, _px: u32, _origin: [f32; 2]) -> Vec<u8> { Vec::new() }
