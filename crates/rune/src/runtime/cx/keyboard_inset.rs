//! Animated software-keyboard inset transitions and scroll-driven interactive keyboard dismissal.

use rune_motion::{Easing, NodeId};

use crate::el::KeyboardDismissMode;
use crate::runtime::input::action::Action;
use crate::runtime::RuntimeCore;

/// Default UIKit keyboard show/hide animation duration in seconds.
pub(crate) const DEFAULT_KEYBOARD_ANIM_SECS: f32 = 0.25;
/// Upper bound on host-reported keyboard animation durations so malformed notifications cannot
/// pin the display link indefinitely.
pub(crate) const MAX_KEYBOARD_ANIM_SECS: f32 = 5.0;
/// Downward touch velocity (view points per second) above which releasing an engaged
/// [`KeyboardDismissMode::Interactive`] drag commits dismissal even above the midpoint.
pub(crate) const INTERACTIVE_DISMISS_VELOCITY_PTS_PER_SEC: f32 = 300.0;

/// Timing curve for an animated software-keyboard inset transition.
///
/// Maps directly to UIKit's `UIKeyboardAnimationCurveUserInfoKey` raw values (`0..=3` for the
/// standard cubic timing curves, and `7` for iOS's default keyboard deceleration curve).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum KeyboardCurve {
    /// Standard ease-in-out (`UIViewAnimationCurveEaseInOut`, raw value `0`).
    EaseInOut,
    /// Standard ease-in (`UIViewAnimationCurveEaseIn`, raw value `1`).
    EaseIn,
    /// Standard ease-out (`UIViewAnimationCurveEaseOut`, raw value `2`).
    EaseOut,
    /// Linear timing (`UIViewAnimationCurveLinear`, raw value `3`).
    Linear,
    /// iOS system keyboard curve (`UIViewAnimationCurve` raw value `7`): fast initial lift with
    /// long smooth deceleration matching UIKit's presentation and dismissal timing.
    #[default]
    IosKeyboard,
}

impl KeyboardCurve {
    /// Converts a UIKit `UIKeyboardAnimationCurveUserInfoKey` integer value into a
    /// [`KeyboardCurve`]. Standard curves `0..=3` map directly; `7` and any private/unknown
    /// UIKit keyboard curve values map to [`KeyboardCurve::IosKeyboard`].
    #[inline]
    pub const fn from_uikit_raw(raw: isize) -> Self {
        match raw {
            0 => Self::EaseInOut,
            1 => Self::EaseIn,
            2 => Self::EaseOut,
            3 => Self::Linear,
            _ => Self::IosKeyboard,
        }
    }

    /// Underlying monotonic [`Easing`] on `[0, 1]`.
    #[inline]
    pub const fn easing(self) -> Easing {
        match self {
            Self::EaseInOut => Easing::EASE_IN_OUT,
            Self::EaseIn => Easing::EASE_IN,
            Self::EaseOut => Easing::EASE_OUT,
            Self::Linear => Easing::LINEAR,
            // Monotonic cubic Bezier closely matching UIKit's curve-7 keyboard deceleration.
            Self::IosKeyboard => Easing::cubic(0.38, 0.70, 0.125, 1.0),
        }
    }

    /// Evaluates eased progress in `[0.0, 1.0]` for normalized elapsed fraction `x`.
    #[inline]
    pub fn eval(self, x: f32) -> f32 {
        if !x.is_finite() {
            return 1.0;
        }
        let clamped = x.clamp(0.0, 1.0);
        if clamped <= 0.0 {
            return 0.0;
        }
        if clamped >= 1.0 {
            return 1.0;
        }
        self.easing().eval(clamped).clamp(0.0, 1.0)
    }
}

/// Sanitizes a keyboard overlap height in logical points (clamping negative/non-finite to `0.0`).
#[inline]
pub(crate) fn sanitize_inset(points: f32) -> f32 {
    if points.is_finite() { points.max(0.0) } else { 0.0 }
}

/// Sanitizes a keyboard animation duration in seconds (`0.0..=MAX_KEYBOARD_ANIM_SECS`).
#[inline]
pub(crate) fn sanitize_duration(secs: f32) -> f32 {
    if secs.is_finite() && secs > 0.0 {
        secs.min(MAX_KEYBOARD_ANIM_SECS)
    } else {
        0.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct KeyboardInsetAnim {
    from: f32,
    to: f32,
    elapsed: f64,
    duration: f64,
    curve: KeyboardCurve,
}

impl KeyboardInsetAnim {
    #[inline]
    fn sample(&self) -> f32 {
        if self.duration <= 0.0 || self.elapsed >= self.duration {
            return self.to;
        }
        let x = (self.elapsed / self.duration).clamp(0.0, 1.0) as f32;
        let p = self.curve.eval(x);
        sanitize_inset(self.from + (self.to - self.from) * p)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct InteractiveKeyboardDrag {
    base_inset: f32,
    engaged: bool,
    current_inset: f32,
    last_y: f32,
    last_time: f64,
    velocity_y: f32,
}

/// Outcome of ending an interactive keyboard-dismiss drag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InteractiveEndOutcome {
    /// No engaged interactive keyboard drag was active.
    None,
    /// Finger released past the dismiss threshold or with sufficient downward fling velocity.
    Dismissed,
    /// Finger released above the threshold (or touch was cancelled) and the keyboard snaps back.
    Restored,
}

/// Tracks the live animated `keyboard_inset`, its settled `target`, any active UIKit-curve
/// transition, and any in-progress [`KeyboardDismissMode::Interactive`] scroll drag.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct KeyboardInsetTracker {
    current: f32,
    target: f32,
    anim: Option<KeyboardInsetAnim>,
    interactive: Option<InteractiveKeyboardDrag>,
    dismiss_requested: bool,
}

impl KeyboardInsetTracker {
    #[inline]
    pub(crate) fn current(&self) -> f32 {
        self.current
    }

    #[inline]
    pub(crate) fn target(&self) -> f32 {
        self.target
    }

    #[inline]
    pub(crate) fn is_animating(&self) -> bool {
        self.anim.is_some()
    }

    #[inline]
    pub(crate) fn has_interactive(&self) -> bool {
        self.interactive.is_some()
    }

    #[inline]
    pub(crate) fn is_interactive_engaged(&self) -> bool {
        self.interactive.is_some_and(|d| d.engaged)
    }

    #[inline]
    pub(crate) fn dismiss_requested(&self) -> bool {
        self.dismiss_requested
    }

    #[inline]
    pub(crate) fn request_dismiss(&mut self) {
        self.dismiss_requested = true;
    }

    #[inline]
    pub(crate) fn take_dismiss_request(&mut self) -> bool {
        std::mem::replace(&mut self.dismiss_requested, false)
    }

    /// Sets the keyboard inset immediately, cancelling any in-flight animation or interactive drag.
    /// Returns whether `current` or `target` changed, or an active animation or engaged drag ended.
    pub(crate) fn set_immediate(&mut self, points: f32) -> bool {
        let clean = sanitize_inset(points);
        let had_anim = self.anim.take().is_some();
        let had_engaged = self.interactive.take().is_some_and(|d| d.engaged);
        let had_active = had_anim || had_engaged;
        if !had_active && self.current == clean && self.target == clean {
            return false;
        }
        self.current = clean;
        self.target = clean;
        true
    }

    /// Starts (or snaps) a transition from the live `current` inset to `target` over
    /// `duration_secs` along `curve`. Snaps immediately when `reduced_motion` is true or
    /// `duration_secs <= 0.0`. Returns `true` when state changed or a new animation started.
    pub(crate) fn animate_to(
        &mut self,
        target: f32,
        duration_secs: f32,
        curve: KeyboardCurve,
        reduced_motion: bool,
    ) -> bool {
        let clean_target = sanitize_inset(target);
        let clean_dur = sanitize_duration(duration_secs);
        let had_engaged = self.interactive.take().is_some_and(|d| d.engaged);

        if reduced_motion || clean_dur == 0.0 || (self.current - clean_target).abs() <= 1e-4 {
            let had_anim = self.anim.take().is_some();
            let changed = self.current != clean_target || self.target != clean_target;
            self.current = clean_target;
            self.target = clean_target;
            return changed || had_anim || had_engaged;
        }

        // Deduplicate back-to-back identical UIKit notifications (e.g. WillChangeFrame + WillShow).
        if let Some(a) = self.anim
            && (a.to - clean_target).abs() <= 1e-4
            && (a.duration - f64::from(clean_dur)).abs() <= 1e-4
            && a.curve == curve
            && a.elapsed <= 1e-4
        {
            return false;
        }

        self.anim = Some(KeyboardInsetAnim {
            from: self.current,
            to: clean_target,
            elapsed: 0.0,
            duration: f64::from(clean_dur),
            curve,
        });
        self.target = clean_target;
        true
    }

    /// Advances any active transition by `dt_secs`. Returns `(changed, landed_positive)`.
    pub(crate) fn step(&mut self, dt_secs: f64, reduced_motion: bool) -> (bool, bool) {
        let Some(mut a) = self.anim else {
            return (false, false);
        };
        if reduced_motion {
            self.anim = None;
            let changed = self.current != a.to || self.target != a.to;
            self.current = a.to;
            self.target = a.to;
            return (changed, changed && self.current > 0.0);
        }
        if dt_secs.is_finite() && dt_secs > 0.0 {
            a.elapsed += dt_secs;
        }
        if a.elapsed >= a.duration {
            self.anim = None;
            let changed = self.current != a.to || self.target != a.to;
            self.current = a.to;
            self.target = a.to;
            return (changed, self.current > 0.0);
        }
        let next = a.sample();
        self.anim = Some(a);
        let changed = (self.current - next).abs() > 1e-5;
        if changed {
            self.current = next;
        }
        (changed, false)
    }

    /// Arms interactive tracking on a scroll viewport if a software keyboard is open or opening.
    pub(crate) fn begin_interactive(&mut self, y: f32, time: f64) -> bool {
        let base = self.target;
        if base <= 0.0 || !y.is_finite() {
            return false;
        }
        self.interactive = Some(InteractiveKeyboardDrag {
            base_inset: base,
            engaged: false,
            current_inset: self.current.min(base),
            last_y: y,
            last_time: if time.is_finite() { time } else { 0.0 },
            velocity_y: 0.0,
        });
        true
    }

    /// Updates an armed interactive drag with the finger's view-point `y` and timestamp `time`.
    /// Returns `true` when `current` changed.
    pub(crate) fn update_interactive(
        &mut self,
        y: f32,
        time: f64,
        view_h: f32,
        zoom: f32,
    ) -> bool {
        let Some(mut drag) = self.interactive else {
            return false;
        };
        if !y.is_finite() || !view_h.is_finite() || view_h <= 0.0 {
            return false;
        }
        let k = if zoom.is_finite() && zoom > 1e-3 { zoom } else { 1.0 };
        if time.is_finite() {
            if time < drag.last_time {
                drag.last_time = time;
            } else {
                let dt = time - drag.last_time;
                if !dt.is_finite() {
                    drag.last_time = time;
                } else if dt > 1e-4 {
                    let inst_v = (y - drag.last_y) / dt as f32;
                    if inst_v.is_finite() {
                        drag.velocity_y = if drag.engaged {
                            drag.velocity_y * 0.4 + inst_v * 0.6
                        } else {
                            inst_v
                        };
                    }
                    drag.last_time = time;
                }
            }
        }
        drag.last_y = y;

        let live_inset = if self.anim.is_some() {
            self.current.min(drag.base_inset)
        } else {
            drag.base_inset
        };
        let engage_top = (view_h - live_inset / k).max(0.0);
        if y > engage_top && live_inset > 0.0 {
            drag.engaged = true;
        }
        if !drag.engaged {
            self.interactive = Some(drag);
            return false;
        }

        self.anim = None;
        let next = ((view_h - y) * k).clamp(0.0, drag.base_inset);
        drag.current_inset = next;
        let changed = (self.current - next).abs() > 1e-4;
        self.current = next;
        self.interactive = Some(drag);
        changed
    }

    /// Ends any active interactive drag, either committing dismissal or restoring the keyboard.
    pub(crate) fn end_interactive(
        &mut self,
        cancelled: bool,
        reduced_motion: bool,
    ) -> InteractiveEndOutcome {
        let Some(drag) = self.interactive.take() else {
            return InteractiveEndOutcome::None;
        };
        if !drag.engaged {
            return InteractiveEndOutcome::None;
        }
        let dismiss = !cancelled
            && (drag.current_inset <= drag.base_inset * 0.5
                || (drag.velocity_y >= INTERACTIVE_DISMISS_VELOCITY_PTS_PER_SEC
                    && drag.current_inset < drag.base_inset));
        if dismiss {
            self.dismiss_requested = true;
            let frac = if drag.base_inset > 0.0 {
                (drag.current_inset / drag.base_inset).clamp(0.25, 1.0)
            } else {
                0.0
            };
            let dur = if drag.current_inset <= 1e-3 {
                0.0
            } else {
                DEFAULT_KEYBOARD_ANIM_SECS * frac
            };
            _ = self.animate_to(0.0, dur, KeyboardCurve::IosKeyboard, reduced_motion);
            InteractiveEndOutcome::Dismissed
        } else {
            let remaining = (drag.base_inset - drag.current_inset).max(0.0);
            let frac = if drag.base_inset > 0.0 {
                (remaining / drag.base_inset).clamp(0.25, 1.0)
            } else {
                0.0
            };
            let dur = if remaining <= 1e-3 {
                0.0
            } else {
                DEFAULT_KEYBOARD_ANIM_SECS * frac
            };
            _ = self.animate_to(drag.base_inset, dur, KeyboardCurve::IosKeyboard, reduced_motion);
            InteractiveEndOutcome::Restored
        }
    }

}

impl RuntimeCore {
    #[inline]
    pub(crate) fn effective_keyboard_reduced_motion(&self) -> bool {
        self.reduced_motion || self.host.system_reduced_motion
    }

    /// Animates [`Cx::keyboard_inset`](crate::Cx::keyboard_inset) smoothly from its current live
    /// value to `target` over `duration_secs` along `curve`, snapping immediately when
    /// `duration_secs <= 0.0` or Reduce Motion is active.
    pub fn animate_keyboard_inset(&mut self, target: f32, duration_secs: f32, curve: KeyboardCurve) {
        let reduced = self.effective_keyboard_reduced_motion();
        if self.host.animate_keyboard_inset(target, duration_secs, curve, reduced) {
            self.commit.dirty = true;
            if !self.host.keyboard_inset_animating() && self.host.keyboard_inset() > 0.0 {
                self.edit.caret_follow = true;
            }
        }
    }

    /// Advances any active keyboard-inset animation by `elapsed` seconds (scaled by `time_scale`)
    /// before this frame's commit so views reading `Cx::keyboard_inset()` see the interpolated
    /// height on the exact frame.
    pub(in crate::runtime) fn step_keyboard_inset(&mut self, elapsed: f64) {
        if !self.host.keyboard_inset_animating() {
            return;
        }
        let step_dt = if self.time_scale.is_finite() && self.time_scale > 0.0 {
            elapsed.max(0.0) * f64::from(self.time_scale)
        } else {
            0.0
        };
        let reduced = self.effective_keyboard_reduced_motion();
        let (changed, landed_positive) = self.host.step_keyboard_inset(step_dt, reduced);
        if changed {
            self.commit.dirty = true;
        }
        if landed_positive {
            self.edit.caret_follow = true;
        }
    }

    /// Takes and clears the pending soft-keyboard dismissal request raised by a scroll viewport's
    /// [`KeyboardDismissMode::OnDrag`] or [`KeyboardDismissMode::Interactive`] gesture.
    #[inline]
    pub fn take_keyboard_dismiss_request(&mut self) -> bool {
        self.host.keyboard_inset.take_dismiss_request()
    }

    /// Whether a scroll viewport gesture has requested soft-keyboard dismissal and the host has
    /// not yet consumed the request.
    #[inline]
    pub fn keyboard_dismiss_requested(&self) -> bool {
        self.host.keyboard_inset.dismiss_requested()
    }

    /// Whether a [`KeyboardDismissMode::Interactive`] touch drag has crossed into the keyboard
    /// band and is actively pulling the keyboard height with the finger.
    #[inline]
    pub fn keyboard_interactive_dismiss_active(&self) -> bool {
        self.host.keyboard_inset.is_interactive_engaged()
    }

    /// Resolves the [`KeyboardDismissMode`] configured on scroll viewport `id`.
    fn scroll_keyboard_dismiss_mode(&self, id: NodeId) -> KeyboardDismissMode {
        self.tree
            .node_index
            .get(&id)
            .map_or(KeyboardDismissMode::None, |&i| {
                self.tree.nodes[i].scroll_edges.keyboard_dismiss
            })
    }

    /// Finds the innermost live, reachable vertical scroll viewport at `(x, y)` that opts into
    /// keyboard dismissal (including non-overflowing scroll containers such as short chat lists).
    fn keyboard_dismiss_scroll_at(&self, x: f32, y: f32) -> Option<(NodeId, KeyboardDismissMode)> {
        let mut at = self.chain_start(x, y);
        while let Some(i) = at {
            if self.subtree_exiting(i) || !self.allowed(i) {
                break;
            }
            let n = &self.tree.nodes[i];
            if n.scroll.is_some() && n.scroll_axes.y() {
                let mode = n.scroll_edges.keyboard_dismiss;
                return (mode != KeyboardDismissMode::None).then_some((n.id, mode));
            }
            at = n.parent();
        }
        None
    }

    /// Dismisses an open software keyboard on scroll drag (`OnDrag`): latches a host dismiss
    /// request, blurs any active editable focus, and—except on web where live `visualViewport`
    /// samples track the real browser dismissal—smoothly animates `keyboard_inset` to `0.0`.
    fn trigger_keyboard_dismiss_on_drag(&mut self) {
        self.trigger_keyboard_dismiss_on_drag_with_anim(!cfg!(target_arch = "wasm32"));
    }

    fn trigger_keyboard_dismiss_on_drag_with_anim(&mut self, animate_inset: bool) {
        let open = self.host.keyboard_inset.target() > 0.0
            || self.host.keyboard_inset.current() > 0.0
            || self.keyboard_target().is_some();
        if !open {
            return;
        }
        self.host.keyboard_inset.request_dismiss();
        if self.keyboard_target().is_some() {
            self.frame.queue.push(Action::Blur);
        }
        if animate_inset {
            let reduced = self.effective_keyboard_reduced_motion();
            if self.host.animate_keyboard_inset(
                0.0,
                DEFAULT_KEYBOARD_ANIM_SECS,
                KeyboardCurve::IosKeyboard,
                reduced,
            ) {
                self.commit.dirty = true;
            }
        } else {
            self.commit.dirty = true;
        }
    }

    /// Handles `KeyboardDismissMode` when a touch pan begins over `origin` (targeting `pan_id`
    /// if an overflowing scroll viewport claimed the pan).
    pub(in crate::runtime) fn begin_touch_keyboard_dismiss(
        &mut self,
        origin: (f32, f32),
        horizontal: bool,
        pan_id: Option<NodeId>,
        down_time: f64,
    ) {
        let target = if let Some(id) = pan_id {
            let mode = self.scroll_keyboard_dismiss_mode(id);
            (mode != KeyboardDismissMode::None).then_some((id, mode))
        } else if !horizontal {
            self.keyboard_dismiss_scroll_at(origin.0, origin.1)
        } else {
            None
        };

        let Some((_, mode)) = target else {
            return;
        };
        match mode {
            KeyboardDismissMode::None => {}
            KeyboardDismissMode::OnDrag => self.trigger_keyboard_dismiss_on_drag(),
            KeyboardDismissMode::Interactive => {
                if !horizontal {
                    _ = self.host.keyboard_inset.begin_interactive(origin.1, down_time);
                }
            }
        }
    }

    /// Feeds touch movement `(y, time)` into an armed [`KeyboardDismissMode::Interactive`] drag.
    pub(in crate::runtime) fn update_touch_keyboard_dismiss(&mut self, y: f32, time: f64) {
        if !self.host.keyboard_inset.has_interactive() {
            return;
        }
        let view_h = self.viewport.1;
        let zoom = self.zoom();
        if self.host.update_interactive_keyboard_inset(y, time, view_h, zoom) {
            self.commit.dirty = true;
        }
    }

    /// Completes or cancels an armed [`KeyboardDismissMode::Interactive`] drag when the touch ends.
    pub(in crate::runtime) fn finish_touch_keyboard_dismiss(&mut self, cancelled: bool) {
        if !self.host.keyboard_inset.has_interactive() {
            return;
        }
        let reduced = self.effective_keyboard_reduced_motion();
        let outcome = self.host.end_interactive_keyboard_inset(cancelled, reduced);
        match outcome {
            InteractiveEndOutcome::None => {}
            InteractiveEndOutcome::Dismissed => {
                if self.keyboard_target().is_some() {
                    self.frame.queue.push(Action::Blur);
                }
                self.commit.dirty = true;
            }
            InteractiveEndOutcome::Restored => {
                self.commit.dirty = true;
            }
        }
    }
}

#[cfg(test)]
#[path = "keyboard_inset_tests.rs"]
mod tests;