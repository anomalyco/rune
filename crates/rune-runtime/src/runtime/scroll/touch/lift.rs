//! Lift-frame coast trimming for touchscreen scrolling.
//!
//! When a finger moves and then lifts within the same frame, the pre-lift `Pan` moves have already
//! displaced the viewport. Stepping the new coast by the full frame `dt` would double-count the
//! portion of the frame the finger already occupied and produce a visible jump at lift.
//!
//! Timestamps are stored on the touch event's own steady clock (`Runtime::touch`'s `time`) and
//! only ever subtracted from each other, so this stays exact regardless of the platform's clock
//! epoch (Android `uptimeMillis`, iOS `UITouch.timestamp`, desktop first-touch `Instant`, Web, or
//! headless tests).

use super::*;

/// Tracks how much of the current frame an active touchscreen pan has already covered so the
/// first coast tick after lift only advances by the remaining fraction of that frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum LiftPhase {
    #[default]
    Idle,
    /// A touchscreen pan is actively moving `(id, horizontal)`.
    Panning {
        id: NodeId,
        horizontal: bool,
        /// Touch-clock timestamp of the latest `Pan` that moved the viewport.
        last_move: f64,
        /// `last_move` latched on the most recent positive-`dt` `Hold` frame tick, if any.
        drawn_move: Option<f64>,
    },
    /// The finger lifted after panning `covered` seconds since the previous drawn frame.
    /// Before the first positive-`dt` coast tick (`frame_seq == None`), `covered` is unscaled
    /// touch-clock seconds; once that frame begins (`frame_seq == Some(seq)`), it is scaled by
    /// `time_scale` and shared across `catch_up` + `dt` within `seq` only.
    Lifted {
        id: NodeId,
        horizontal: bool,
        covered: f64,
        frame_seq: Option<u64>,
    },
}

impl LiftPhase {
    /// Clears tracking when it belongs to `(id, horizontal)`.
    #[inline]
    pub(crate) fn clear_for(&mut self, id: NodeId, horizontal: bool) {
        match *self {
            Self::Panning { id: cid, horizontal: ch, .. }
            | Self::Lifted { id: cid, horizontal: ch, .. }
                if cid == id && ch == horizontal =>
            {
                *self = Self::Idle;
            }
            _ => {}
        }
    }

    /// Records a `Pan` that actually moved `(id, horizontal)` at touch-clock `event_time`.
    /// Non-touch pans (`event_time == None`) or non-finite timestamps clear tracking.
    #[inline]
    pub(crate) fn note_pan(&mut self, id: NodeId, horizontal: bool, event_time: Option<f64>) {
        let Some(t) = event_time.filter(|t| t.is_finite()) else {
            *self = Self::Idle;
            return;
        };
        match *self {
            Self::Panning { id: cid, horizontal: ch, last_move, drawn_move }
                if cid == id && ch == horizontal && t >= last_move =>
            {
                *self = Self::Panning { id, horizontal, last_move: t, drawn_move };
            }
            _ => {
                *self = Self::Panning { id, horizontal, last_move: t, drawn_move: None };
            }
        }
    }

    /// Latches the latest panned timestamp on a real (`dt > 0`) `Hold` frame tick.
    /// Zero-`dt` commit/reflow ticks are ignored so they never swallow in-frame finger travel.
    #[inline]
    pub(crate) fn note_hold(&mut self, id: NodeId, horizontal: bool, dt: f32) {
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }
        if let Self::Panning { id: cid, horizontal: ch, last_move, drawn_move } = self
            && *cid == id
            && *ch == horizontal
        {
            *drawn_move = Some(*last_move);
        }
    }

    /// Converts an active touchscreen pan into a pending lift-frame trim when `fling` is `true`
    /// (a touchscreen lift with non-zero release velocity). Slow/zero-velocity lifts and trackpad
    /// lifts clear tracking so overscroll rebounds never stall for a frame.
    #[inline]
    pub(crate) fn note_lift(&mut self, id: NodeId, horizontal: bool, fling: bool) {
        if !fling {
            self.clear_for(id, horizontal);
            return;
        }
        let next = match *self {
            Self::Panning { id: cid, horizontal: ch, last_move, drawn_move: Some(drawn) }
                if cid == id && ch == horizontal =>
            {
                let covered = last_move - drawn;
                if covered.is_finite() && covered > 0.0 {
                    Self::Lifted { id, horizontal, covered, frame_seq: None }
                } else {
                    Self::Idle
                }
            }
            _ => Self::Idle,
        };
        *self = next;
    }

    /// Returns the coast step `dt` for `(id, horizontal)`, subtracting any unconsumed pre-lift pan
    /// duration belonging to the lift frame. Zero-`dt` ticks leave pending state intact, and any
    /// excess coverage (e.g. a dropped frame or pause) is discarded once `frame_seq` advances.
    #[inline]
    pub(crate) fn coast_dt(
        &mut self,
        id: NodeId,
        horizontal: bool,
        touch_origin: bool,
        dt: f32,
        time_scale: f32,
        seq: u64,
    ) -> f32 {
        if !touch_origin {
            self.clear_for(id, horizontal);
            return dt;
        }
        if !dt.is_finite() || dt <= 0.0 {
            return dt;
        }
        let Self::Lifted { id: cid, horizontal: ch, covered, frame_seq } = *self else {
            self.clear_for(id, horizontal);
            return dt;
        };
        if cid != id || ch != horizontal {
            *self = Self::Idle;
            return dt;
        }
        let budget = match frame_seq {
            None => {
                let scale = if time_scale.is_finite() && time_scale > 0.0 {
                    f64::from(time_scale)
                } else {
                    1.0
                };
                covered * scale
            }
            Some(prev) if prev == seq => covered,
            Some(_) => {
                *self = Self::Idle;
                return dt;
            }
        };
        let dt64 = f64::from(dt);
        let skip = budget.min(dt64);
        let rem = budget - skip;
        *self = if rem > 0.0 {
            Self::Lifted { id, horizontal, covered: rem, frame_seq: Some(seq) }
        } else {
            Self::Idle
        };
        (dt64 - skip) as f32
    }
}

impl RuntimeCore {
    /// Own the touched viewport's panned axis through momentum and its edge return. Other
    /// viewports use the native wheel path, including native clamping and stick-to-bottom.
    #[doc(hidden)] pub fn step_touch_scroll(&mut self, id: NodeId, overflow: f64, dt: f32, horizontal: bool) -> Option<bool> {
        if self.is_touch_viewport_hidden(id) {
            return None;
        }
        let tick_dt = match self.pointer.touch_scroll() {
            Some(TouchScroll::Coasting { id: cid, horizontal: ch, touch_origin, .. })
                if cid == id && ch == horizontal =>
            {
                self.scroll.touch_lift.coast_dt(
                    id,
                    horizontal,
                    touch_origin,
                    dt,
                    self.time_scale,
                    self.frame.frame_seq,
                )
            }
            Some(t) if t.id() == id && t.horizontal() == horizontal => {
                self.scroll.touch_lift.note_hold(id, horizontal, dt);
                dt
            }
            _ => dt,
        };
        let effects = step(
            self.pointer.touch_scroll_mut(),
            TouchEvent::Tick { id, horizontal, overflow, dt: tick_dt },
        );
        let active = self.apply_touch(effects);
        if active == Some(false) && self.pointer.touch_scroll().is_none() {
            self.scroll.touch_lift.clear_for(id, horizontal);
        }
        active
    }
}
