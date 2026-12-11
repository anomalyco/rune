//! Docked presentation layout enum for [`super::PerfPanel`].

use crate::ui::layout_full::{BOTTOM_AUTO_TAPE_HEIGHT, RIGHT_AUTO_TAPE_WIDTH, right_full_width};

/// Docked presentation layout of [`super::PerfPanel`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PerfLayout {
    /// Chromeless `36 pt` horizontal telemetry strip (default on open).
    #[default]
    BottomTape,
    /// Expanded `166 pt` 3-column Budget Waterfall bottom deck.
    BottomFull,
    /// Chromeless `52 pt` vertical seismograph wall strip.
    RightTape,
    /// Expanded `300..340 pt` stacked vertical right panel.
    RightFull,
}

impl PerfLayout {
    /// The layout on the `bottom` or right edge at `compact` tape or expanded full density.
    #[inline]
    const fn at(bottom: bool, compact: bool) -> Self {
        match (bottom, compact) {
            (true, true) => Self::BottomTape,
            (true, false) => Self::BottomFull,
            (false, true) => Self::RightTape,
            (false, false) => Self::RightFull,
        }
    }
    /// Cycles through all four layouts: `BottomTape -> BottomFull -> RightTape -> RightFull`.
    #[inline]
    pub const fn next(self) -> Self {
        Self::at(self.is_bottom() == self.is_compact(), !self.is_compact())
    }
    /// Toggles between compact tape and expanded full mode on the same window edge.
    #[inline]
    pub const fn toggle_compact(self) -> Self {
        Self::at(self.is_bottom(), !self.is_compact())
    }
    /// Moves the panel between bottom and right edges while preserving compact vs full density.
    #[inline]
    pub const fn toggle_edge(self) -> Self {
        Self::at(!self.is_bottom(), self.is_compact())
    }
    /// Returns `true` for [`Self::BottomTape`] and [`Self::RightTape`].
    #[inline]
    pub const fn is_compact(self) -> bool {
        matches!(self, Self::BottomTape | Self::RightTape)
    }
    /// Returns `true` for [`Self::BottomTape`] and [`Self::BottomFull`].
    #[inline]
    pub const fn is_bottom(self) -> bool {
        matches!(self, Self::BottomTape | Self::BottomFull)
    }
    /// Returns `true` for [`Self::RightTape`] and [`Self::RightFull`].
    #[inline]
    pub const fn is_right(self) -> bool {
        !self.is_bottom()
    }

    /// Returns `true` when `(avail_w, avail_h)` is too tight for the expanded layout on this edge,
    /// forcing tape mode and hiding the expand chevron (non-positive or non-finite sizes: `false`).
    #[inline]
    pub fn is_forced_compact(self, avail_w: f32, avail_h: f32) -> bool {
        let given = |v: f32| v.is_finite() && v > 0.0;
        if self.is_bottom() {
            given(avail_h) && avail_h < BOTTOM_AUTO_TAPE_HEIGHT
        } else {
            given(avail_w) && right_full_width(avail_w) < RIGHT_AUTO_TAPE_WIDTH
        }
    }

    /// Resolves the effective render layout for `(avail_w, avail_h)` without mutating the saved
    /// preference: a full layout collapses to its edge's tape when [`Self::is_forced_compact`].
    #[inline]
    pub fn effective_for_viewport(self, avail_w: f32, avail_h: f32) -> Self {
        let compact = self.is_compact() || self.is_forced_compact(avail_w, avail_h);
        Self::at(self.is_bottom(), compact)
    }
    /// Human-readable layout label.
    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::BottomTape => "Bottom tape",
            Self::BottomFull => "Bottom full",
            Self::RightTape => "Right tape",
            Self::RightFull => "Right full",
        }
    }
}
