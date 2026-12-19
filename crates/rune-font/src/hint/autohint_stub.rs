//! Inert autohinter stub retained when `autohint` is disabled or on browser `wasm32`.

use crate::be::F2Dot14;
use crate::sfnt::FontRef;

/// Maximum number of vertical blue zones tracked by [`AutoHintMetrics`].
pub const MAX_BLUE_ZONES: usize = 6;

/// Vertical alignment zone (baseline, x-height, cap-height, ascender, or descender).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BlueZone {
    pub ref_y: f32,
    pub shoot_y: f32,
    pub fitted_ref: f32,
    pub fitted_shoot: f32,
    pub top: bool,
    pub active: bool,
}

/// Inert stub retained when `autohint` is disabled or on browser `wasm32`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutoHintMetrics {
    _private: (),
}

impl AutoHintMetrics {
    /// Returns inert fallback metrics when autohinting is compiled out.
    pub fn from_units_per_em(_units_per_em: u16, _ppem: f32) -> Self { Self { _private: () } }
    /// Returns inert fallback metrics when autohinting is compiled out.
    pub fn from_font(_font: &FontRef<'_>, _ppem: f32, _coords: &[F2Dot14]) -> Self {
        Self { _private: () }
    }
    /// Returns an empty slice when autohinting is compiled out.
    pub fn blue_zones(&self) -> &[BlueZone] { &[] }
    /// Returns `0.0` when autohinting is compiled out.
    pub const fn scale(&self) -> f32 { 0.0 }
    /// Returns `0.0` when autohinting is compiled out.
    pub const fn ppem(&self) -> f32 { 0.0 }
    /// Returns `0.0` when autohinting is compiled out.
    pub const fn blue_scale(&self) -> f32 { 0.0 }
    /// Returns `false` when autohinting is compiled out.
    pub const fn suppresses_overshoot(&self) -> bool { false }
    /// Returns `None` when autohinting is compiled out.
    pub fn snap_blue(&self, _y_px: f32, _top: bool) -> Option<f32> { None }
}

/// No-op stub retained when `autohint` is disabled or on browser `wasm32`.
pub fn autohint_points(
    _metrics: &AutoHintMetrics,
    _points: &mut [(f32, f32)],
    _on_curve: &[bool],
    _contours: &[(usize, usize)],
) {
}
