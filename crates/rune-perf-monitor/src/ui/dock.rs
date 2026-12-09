//! Docked presentation layout enum for [`super::PerfPanel`].

use crate::ui::layout_full::{BOTTOM_AUTO_TAPE_HEIGHT, RIGHT_AUTO_TAPE_WIDTH, right_full_width};

/// Docked presentation layout of [`super::PerfPanel`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PerfLayout {
    /// Chromeless `46 pt` horizontal seismograph strip (default on open).
    #[default]
    BottomTape,
    /// Expanded `224 pt` 3-column bottom instrument deck.
    BottomFull,
    /// Chromeless `52 pt` vertical seismograph wall strip.
    RightTape,
    /// Expanded `300..340 pt` stacked vertical right panel.
    RightFull,
}

impl PerfLayout {
    /// Cycles through all four layouts: `BottomTape -> BottomFull -> RightTape -> RightFull`.
    #[inline]
    pub const fn next(self) -> Self {
        match self {
            Self::BottomTape => Self::BottomFull,
            Self::BottomFull => Self::RightTape,
            Self::RightTape => Self::RightFull,
            Self::RightFull => Self::BottomTape,
        }
    }

    /// Toggles between compact tape and expanded full mode on the same window edge.
    #[inline]
    pub const fn toggle_compact(self) -> Self {
        match self {
            Self::BottomTape => Self::BottomFull,
            Self::BottomFull => Self::BottomTape,
            Self::RightTape => Self::RightFull,
            Self::RightFull => Self::RightTape,
        }
    }

    /// Moves the panel between bottom and right edges while preserving compact vs full density.
    #[inline]
    pub const fn toggle_edge(self) -> Self {
        match self {
            Self::BottomTape => Self::RightTape,
            Self::RightTape => Self::BottomTape,
            Self::BottomFull => Self::RightFull,
            Self::RightFull => Self::BottomFull,
        }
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
        matches!(self, Self::RightTape | Self::RightFull)
    }

    /// Returns `true` when `(avail_w, avail_h)` is too tight to show the expanded layout on this
    /// edge, forcing compact tape mode and hiding the expand chevron.
    ///
    /// Non-positive or non-finite dimensions are treated as unspecified (`false`).
    #[inline]
    pub fn is_forced_compact(self, avail_w: f32, avail_h: f32) -> bool {
        if self.is_bottom() {
            avail_h.is_finite() && avail_h > 0.0 && avail_h < BOTTOM_AUTO_TAPE_HEIGHT
        } else {
            avail_w.is_finite()
                && avail_w > 0.0
                && right_full_width(avail_w) < RIGHT_AUTO_TAPE_WIDTH
        }
    }

    /// Resolves the effective render layout for `(avail_w, avail_h)` without mutating the saved
    /// layout preference: collapses `BottomFull -> BottomTape` when `0 < avail_h < 340 pt` and
    /// `RightFull -> RightTape` when `right_full_width(avail_w) < 220 pt`.
    #[inline]
    pub fn effective_for_viewport(self, avail_w: f32, avail_h: f32) -> Self {
        if !self.is_compact() && self.is_forced_compact(avail_w, avail_h) {
            self.toggle_compact()
        } else {
            self
        }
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
