//! Rune: maps macOS `swipeWithEvent:` (`NSEventTypeSwipe`) deltas and phases to history
//! navigation buttons (`MouseButton::Back` / `MouseButton::Forward`).
//!
//! Kept free of AppKit types so every platform can run its unit tests; `view.rs` asserts the
//! raw `NSEventPhase` bit values against `objc2_app_kit::NSEventPhase` at compile time.

use crate::event::MouseButton;

/// `NSEventPhaseNone` (discrete, non-phased swipe event).
pub(crate) const PHASE_NONE: u64 = 0;
/// `NSEventPhaseBegan`.
#[cfg_attr(not(any(macos_platform, test)), allow(dead_code))]
pub(crate) const PHASE_BEGAN: u64 = 1 << 0;
/// `NSEventPhaseStationary`.
#[cfg_attr(not(any(macos_platform, test)), allow(dead_code))]
pub(crate) const PHASE_STATIONARY: u64 = 1 << 1;
/// `NSEventPhaseChanged`.
#[cfg_attr(not(any(macos_platform, test)), allow(dead_code))]
pub(crate) const PHASE_CHANGED: u64 = 1 << 2;
/// `NSEventPhaseEnded`.
pub(crate) const PHASE_ENDED: u64 = 1 << 3;
/// `NSEventPhaseCancelled`.
#[cfg_attr(not(any(macos_platform, test)), allow(dead_code))]
pub(crate) const PHASE_CANCELLED: u64 = 1 << 4;
/// `NSEventPhaseMayBegin`.
#[cfg_attr(not(any(macos_platform, test)), allow(dead_code))]
pub(crate) const PHASE_MAY_BEGIN: u64 = 1 << 5;

/// Maps an AppKit `swipeWithEvent:` (`deltaX`, `deltaY`, `phase`) to a history mouse button.
///
/// AppKit's `NSEvent.deltaX` convention for swipe events uses positive values (typically `1.0`)
/// for a swipe left (Back) and negative values (typically `-1.0`) for a swipe right (Forward).
/// Discrete swipes arrive with `PHASE_NONE` or `PHASE_ENDED`; phased swipes fire once on
/// `PHASE_ENDED` and ignore intermediate or cancelled phases. Vertical, zero, diagonal, and
/// non-finite deltas map to `None`.
pub(crate) fn swipe_button(delta_x: f64, delta_y: f64, phase: u64) -> Option<MouseButton> {
    if phase != PHASE_NONE && phase != PHASE_ENDED {
        return None;
    }
    if !delta_x.is_finite() || !delta_y.is_finite() || delta_x.abs() <= delta_y.abs() {
        return None;
    }
    if delta_x > 0.0 {
        Some(MouseButton::Back)
    } else {
        Some(MouseButton::Forward)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discrete_horizontal_swipes_map_to_back_and_forward() {
        assert_eq!(swipe_button(1.0, 0.0, PHASE_NONE), Some(MouseButton::Back));
        assert_eq!(swipe_button(-1.0, 0.0, PHASE_NONE), Some(MouseButton::Forward));
        assert_eq!(swipe_button(1.0, 0.0, PHASE_ENDED), Some(MouseButton::Back));
        assert_eq!(swipe_button(-1.0, 0.0, PHASE_ENDED), Some(MouseButton::Forward));
    }

    #[test]
    fn phased_swipe_fires_once_when_it_ends() {
        let sequence = [
            (1.0, 0.0, PHASE_MAY_BEGIN),
            (1.0, 0.0, PHASE_BEGAN),
            (1.0, 0.0, PHASE_STATIONARY),
            (1.0, 0.0, PHASE_CHANGED),
            (1.0, 0.0, PHASE_ENDED),
        ];
        let fired: Vec<MouseButton> =
            sequence.into_iter().filter_map(|(dx, dy, p)| swipe_button(dx, dy, p)).collect();
        assert_eq!(fired, [MouseButton::Back]);

        let forward_sequence = [
            (-1.0, 0.0, PHASE_BEGAN),
            (-1.0, 0.0, PHASE_CHANGED),
            (-1.0, 0.0, PHASE_ENDED),
        ];
        let fired: Vec<MouseButton> = forward_sequence
            .into_iter()
            .filter_map(|(dx, dy, p)| swipe_button(dx, dy, p))
            .collect();
        assert_eq!(fired, [MouseButton::Forward]);
    }

    #[test]
    fn cancelled_swipe_never_fires() {
        let cancelled = [
            (1.0, 0.0, PHASE_BEGAN),
            (1.0, 0.0, PHASE_CHANGED),
            (1.0, 0.0, PHASE_CANCELLED),
            (-1.0, 0.0, PHASE_CANCELLED),
        ];
        for (dx, dy, phase) in cancelled {
            assert_eq!(swipe_button(dx, dy, phase), None);
        }
    }

    #[test]
    fn vertical_zero_diagonal_and_non_finite_swipes_are_ignored() {
        for phase in [PHASE_NONE, PHASE_ENDED] {
            assert_eq!(swipe_button(0.0, 1.0, phase), None);
            assert_eq!(swipe_button(0.0, -1.0, phase), None);
            assert_eq!(swipe_button(0.0, 0.0, phase), None);
            assert_eq!(swipe_button(-0.0, 0.0, phase), None);
            assert_eq!(swipe_button(1.0, 1.0, phase), None);
            assert_eq!(swipe_button(-1.0, -1.0, phase), None);
            assert_eq!(swipe_button(0.4, 1.0, phase), None);
            assert_eq!(swipe_button(f64::NAN, 0.0, phase), None);
            assert_eq!(swipe_button(1.0, f64::NAN, phase), None);
            assert_eq!(swipe_button(f64::INFINITY, 0.0, phase), None);
            assert_eq!(swipe_button(f64::NEG_INFINITY, 0.0, phase), None);
        }
        // Predominantly horizontal fractional deltas still map cleanly.
        assert_eq!(swipe_button(1.0, 0.25, PHASE_ENDED), Some(MouseButton::Back));
        assert_eq!(swipe_button(-0.8, 0.2, PHASE_NONE), Some(MouseButton::Forward));
    }
}
