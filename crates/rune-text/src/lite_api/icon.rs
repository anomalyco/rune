//! Static/dynamic SVG icon descriptors (from `rune_text_types::icon`) and animation stubs.

use rune_motion::{AnimPlayback, PlaybackClock};

use super::atlas::GlyphQuad;
pub use super::dynicon::DynamicIconCache;
pub use rune_text_types::icon::{
    DynamicIconError, DynamicIconId, DynamicIconLimits, Facing, Icon, IconCacheKey, IconKind,
    IconSource, OwnedIcon, SanitizedSvg, SvgDiagnostic, SvgDiagnosticKind, SvgLimits,
    admit_icon_svg, sanitize_svg, set_icon_swap, set_icon_swap_size, swap_id, swap_state,
    swapped_size,
};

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

pub trait OwnedIconCoverage {
    fn coverage(&self, px: u32) -> Vec<u8>;
    fn coverage_scaled(&self, px: u32, stroke_scale: f32) -> Vec<u8>;
}

impl OwnedIconCoverage for OwnedIcon {
    fn coverage(&self, _px: u32) -> Vec<u8> { Vec::new() }
    fn coverage_scaled(&self, _px: u32, _stroke_scale: f32) -> Vec<u8> { Vec::new() }
}

pub fn icon_coverage(_icon: &Icon, _px: u32) -> Vec<u8> { Vec::new() }
pub fn icon_coverage_owned(_icon: &OwnedIcon, _px: u32) -> Vec<u8> { Vec::new() }
pub fn icon_coverage_owned_scaled(_icon: &OwnedIcon, _px: u32, _stroke_scale: f32) -> Vec<u8> { Vec::new() }
pub fn icon_coverage_source(_icon: &IconSource, _px: u32) -> Vec<u8> { Vec::new() }
pub fn icon_coverage_scaled(_icon: &Icon, _px: u32, _stroke_scale: f32) -> Vec<u8> { Vec::new() }
pub fn icon_coverage_placed(_icon: &Icon, _px: u32, _origin: [f32; 2]) -> Vec<u8> { Vec::new() }
