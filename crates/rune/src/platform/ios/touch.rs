//! Pure UIKit `UITouch` phase mapping, coordinate sanitization, and active-finger tracking.
//!
//! Compiled on every target so host unit tests verify touch translation, deduplication, and
//! background cancellation without a device or simulator.

use crate::TouchPhase;

/// `UITouchPhaseBegan` (0).
pub(crate) const UI_TOUCH_PHASE_BEGAN: isize = 0;
/// `UITouchPhaseMoved` (1).
pub(crate) const UI_TOUCH_PHASE_MOVED: isize = 1;
/// `UITouchPhaseStationary` (2) — finger did not move; skipped so Rune avoids redundant moves.
pub(crate) const UI_TOUCH_PHASE_STATIONARY: isize = 2;
/// `UITouchPhaseEnded` (3).
pub(crate) const UI_TOUCH_PHASE_ENDED: isize = 3;
/// `UITouchPhaseCancelled` (4).
pub(crate) const UI_TOUCH_PHASE_CANCELLED: isize = 4;

/// Maximum simultaneous active touches tracked by one `RuneView` (iPad supports up to 11).
pub(crate) const MAX_ACTIVE_TOUCHES: usize = 16;

/// Maps UIKit's `UITouchPhase` raw integer to a Rune [`TouchPhase`].
/// Stationary and hover/region phases return `None`.
#[inline]
pub(crate) fn phase_from_raw(raw: isize) -> Option<TouchPhase> {
    match raw {
        UI_TOUCH_PHASE_BEGAN => Some(TouchPhase::Started),
        UI_TOUCH_PHASE_MOVED => Some(TouchPhase::Moved),
        UI_TOUCH_PHASE_ENDED => Some(TouchPhase::Ended),
        UI_TOUCH_PHASE_CANCELLED => Some(TouchPhase::Cancelled),
        UI_TOUCH_PHASE_STATIONARY => None,
        _ => None,
    }
}

/// Converts a live `UITouch *` pointer address into a stable Rune touch identifier.
/// UIKit reuses the same `UITouch` object for the entire lifetime of one finger contact.
#[inline]
#[cfg_attr(not(any(test, target_os = "ios")), allow(dead_code))]
pub(crate) fn touch_id_from_ptr(ptr: usize) -> u64 {
    ptr as u64
}

/// Sanitizes a UIKit `CGPoint` in logical view points. Rejects non-finite coordinates.
#[inline]
pub(crate) fn sanitize_point(x: f32, y: f32) -> Option<(f32, f32)> {
    (x.is_finite() && y.is_finite()).then_some((x, y))
}

/// Sanitizes a `UITouch.timestamp` (`NSTimeInterval` in seconds since boot).
#[inline]
pub(crate) fn sanitize_timestamp(time_secs: f64) -> f64 {
    if time_secs.is_finite() && time_secs >= 0.0 {
        time_secs
    } else {
        0.0
    }
}

/// Tracks active finger contacts on a `RuneView` so stray moves/ends are dropped and every live
/// contact can be cleanly cancelled when the view detaches or the app enters the background.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TouchTracker {
    active: Vec<u64>,
}

impl TouchTracker {
    /// Records one touch transition and returns `true` when it should be forwarded to Rune.
    pub(crate) fn record(&mut self, id: u64, phase: TouchPhase) -> bool {
        match phase {
            TouchPhase::Started => {
                if self.active.contains(&id) {
                    return false;
                }
                if self.active.len() >= MAX_ACTIVE_TOUCHES {
                    return false;
                }
                self.active.push(id);
                true
            }
            TouchPhase::Moved => self.active.contains(&id),
            TouchPhase::Ended | TouchPhase::Cancelled => {
                if let Some(pos) = self.active.iter().position(|&t| t == id) {
                    self.active.swap_remove(pos);
                    true
                } else {
                    false
                }
            }
        }
    }

    /// Drains every currently active touch ID in registration order so the host can emit
    /// [`TouchPhase::Cancelled`] for each finger when backgrounded or detached.
    pub(crate) fn cancel_all(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.active)
    }

    /// Number of currently active fingers.
    #[cfg(test)]
    #[inline]
    pub(crate) fn active_count(&self) -> usize {
        self.active.len()
    }
}
