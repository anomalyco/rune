//! Docked presentation layout enum for [`super::PerfPanel`].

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
