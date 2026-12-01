//! Sampling frequency configuration for animated vector graphics (such as monochrome SMIL SVG icons).

use std::hash::{Hash, Hasher};

use crate::Cycle;

/// Sampling frequency for animated vector graphics (monochrome SMIL SVG icons and future vector
/// animation surfaces).
///
/// Follows Rune's `fps` convention ([`Cycle::DISPLAY_RATE`], [`crate::LoopSpec::fps`]):
/// - [`Self::DISPLAY_RATE`] (`0.0`): sample on the host display link while active motion runs
///   (60/120 Hz, still respecting window `ambient_fps` when unsteered and sleeping on flat holds
///   or once finished).
/// - Positive finite Hz (clamped to `>= 1.0` Hz): cap sampling to `1.0 / fps` seconds with
///   timer wakes and forward pixel-change probing.
///
/// Animated SVG icons default to [`Self::ICON_DEFAULT`] (`30.0` Hz).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnimRate {
    fps: f32,
}

impl AnimRate {
    /// Default sampling rate in Hz for animated monochrome SVG icons.
    pub const DEFAULT_ICON_FPS: f32 = 30.0;

    /// Sample on every host display frame while active motion runs (`0.0`, [`Cycle::DISPLAY_RATE`]).
    pub const DISPLAY_RATE: Self = Self { fps: Cycle::DISPLAY_RATE };

    /// Default sampling rate for animated monochrome SVG icons (`30.0` Hz).
    pub const ICON_DEFAULT: Self = Self { fps: Self::DEFAULT_ICON_FPS };

    /// Normalizes a requested rate in Hz: finite positive values clamp to at least `1.0` Hz;
    /// [`Cycle::DISPLAY_RATE`] (`0.0`), negative, and non-finite values select
    /// [`Self::DISPLAY_RATE`].
    #[inline]
    pub const fn from_fps(fps: f32) -> Self {
        if fps.is_finite() && fps > 0.0 {
            Self { fps: if fps < 1.0 { 1.0 } else { fps } }
        } else {
            Self::DISPLAY_RATE
        }
    }

    /// Configured sampling frequency in Hz, or `0.0` ([`Cycle::DISPLAY_RATE`]) for display rate.
    #[inline]
    pub const fn fps(self) -> f32 {
        self.fps
    }

    /// True when active motion rides the host display link instead of a capped timer.
    #[inline]
    pub const fn is_display_rate(self) -> bool {
        self.fps == Cycle::DISPLAY_RATE
    }

    /// Minimum sampling interval in seconds for capped rates, or `None` for [`Self::DISPLAY_RATE`].
    #[inline]
    pub const fn step_secs(self) -> Option<f64> {
        if self.fps == Cycle::DISPLAY_RATE {
            None
        } else {
            Some(1.0 / (self.fps as f64))
        }
    }
}

impl Eq for AnimRate {}

impl Hash for AnimRate {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.fps.to_bits().hash(state);
    }
}

#[cfg(test)]
#[path = "rate_tests.rs"]
mod tests;
