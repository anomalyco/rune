//! Animated software-keyboard inset transitions and scroll-driven interactive keyboard dismissal.

use rune_motion::Easing;

/// Default UIKit keyboard show/hide animation duration in seconds.
#[doc(hidden)] pub const DEFAULT_KEYBOARD_ANIM_SECS: f32 = 0.25;
/// Upper bound on host-reported keyboard animation durations so malformed notifications cannot
/// pin the display link indefinitely.
#[doc(hidden)] pub const MAX_KEYBOARD_ANIM_SECS: f32 = 5.0;
/// Downward touch velocity (view points per second) above which releasing an engaged
/// [`KeyboardDismissMode::Interactive`](crate::el::KeyboardDismissMode::Interactive) drag commits dismissal even above the midpoint.
#[doc(hidden)] pub const INTERACTIVE_DISMISS_VELOCITY_PTS_PER_SEC: f32 = 300.0;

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

/// Per-commit policy for Rune's automatic whole-canvas shift on mobile web when a software
/// keyboard overlays the visual viewport (such as iOS Safari and Android Chrome `resizes-visual`).
///
/// Pass to [`Cx::keyboard_shift`](crate::Cx::keyboard_shift). When called multiple times in a
/// commit, the last call wins (including `Auto` overriding an earlier `Enabled` or `Disabled`),
/// and calls inside a `memo` or `region` replay in call order on cache hits. Ignored on native
/// platforms, embedded/page canvases, and browsers that shrink the layout viewport
/// (`resizes-content`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum KeyboardShift {
    /// Default: keep automatic canvas shift enabled unless this commit reads
    /// [`Cx::keyboard_inset`](crate::Cx::keyboard_inset),
    /// [`Cx::keyboard_inset_target`](crate::Cx::keyboard_inset_target), or
    /// [`Cx::visible_viewport`](crate::Cx::visible_viewport) (including inside a reused `memo` or
    /// mounted `RetainedRegion`).
    #[default]
    Auto,
    /// Keep automatic canvas shift enabled for this commit even if the view reads keyboard-inset
    /// or visible-viewport metrics.
    Enabled,
    /// Suppress automatic canvas shift for this commit (and keep iOS Safari scroll-drift
    /// realignment active), signalling that the view handles keyboard overlap itself.
    Disabled,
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
#[doc(hidden)] pub fn sanitize_inset(points: f32) -> f32 {
    if points.is_finite() { points.max(0.0) } else { 0.0 }
}

/// Sanitizes a keyboard animation duration in seconds (`0.0..=MAX_KEYBOARD_ANIM_SECS`).
#[inline]
#[doc(hidden)] pub fn sanitize_duration(secs: f32) -> f32 {
    if secs.is_finite() && secs > 0.0 {
        secs.min(MAX_KEYBOARD_ANIM_SECS)
    } else {
        0.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct KeyboardInsetAnim {
    #[doc(hidden)] pub from: f32,
    #[doc(hidden)] pub to: f32,
    #[doc(hidden)] pub elapsed: f64,
    #[doc(hidden)] pub duration: f64,
    #[doc(hidden)] pub curve: KeyboardCurve,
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
#[doc(hidden)] pub struct InteractiveKeyboardDrag {
    #[doc(hidden)] pub base_inset: f32,
    #[doc(hidden)] pub engaged: bool,
    #[doc(hidden)] pub current_inset: f32,
    #[doc(hidden)] pub last_y: f32,
    #[doc(hidden)] pub last_time: f64,
    #[doc(hidden)] pub velocity_y: f32,
}

/// Outcome of ending an interactive keyboard-dismiss drag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum InteractiveEndOutcome {
    /// No engaged interactive keyboard drag was active.
    None,
    /// Finger released past the dismiss threshold or with sufficient downward fling velocity.
    Dismissed,
    /// Finger released above the threshold (or touch was cancelled) and the keyboard snaps back.
    Restored,
}

/// How the active platform host executes
/// [`KeyboardDismissMode::Interactive`](crate::el::KeyboardDismissMode::Interactive).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum InteractiveKeyboardMode {
    /// Runtime tracks `keyboard_inset` directly (default for headless runtimes and iOS, where
    /// UIKit's `UIScrollView` pan recognizer moves the system keyboard in lockstep with the touch).
    #[default]
    RuntimeDriven,
    /// Host drives the system keyboard through an explicit animation controller (such as Android
    /// API 30+ `WindowInsetsAnimationController`). The tracker emits
    /// [`InteractiveKeyboardCommand`]s and preserves an engaged drag across live host inset
    /// samples delivered via [`KeyboardInsetTracker::set_host_sample`].
    HostDriven,
    /// Host cannot move the system keyboard interactively (such as Android below API 30 or mobile
    /// web); `KeyboardDismissMode::Interactive` falls back to `OnDrag`.
    FallbackOnDrag,
}

/// Pending host command emitted by [`KeyboardInsetTracker`] while in
/// [`InteractiveKeyboardMode::HostDriven`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum InteractiveKeyboardCommand {
    /// Move the system keyboard so its bottom overlap matches `inset` logical points.
    Update { inset: f32 },
    /// Finish the controlled keyboard drag by dismissing (`dismiss == true`) or restoring it over
    /// `duration_secs` (`0.0` when snapping immediately).
    Finish { dismiss: bool, duration_secs: f32 },
}

/// Tracks the live animated `keyboard_inset`, its settled `target`, any active UIKit-curve
/// transition, and any in-progress [`KeyboardDismissMode::Interactive`](crate::el::KeyboardDismissMode::Interactive) scroll drag.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct KeyboardInsetTracker {
    current: f32,
    target: f32,
    #[doc(hidden)] pub anim: Option<KeyboardInsetAnim>,
    #[doc(hidden)] pub interactive: Option<InteractiveKeyboardDrag>,
    dismiss_requested: bool,
    mode: InteractiveKeyboardMode,
    pending_command: Option<InteractiveKeyboardCommand>,
}

impl KeyboardInsetTracker {
    #[inline]
    #[doc(hidden)] pub fn current(&self) -> f32 {
        self.current
    }

    #[inline]
    #[doc(hidden)] pub fn target(&self) -> f32 {
        self.target
    }

    #[inline]
    #[doc(hidden)] pub fn is_animating(&self) -> bool {
        self.anim.is_some()
    }

    #[inline]
    #[doc(hidden)] pub fn has_interactive(&self) -> bool {
        self.interactive.is_some()
    }

    #[inline]
    #[doc(hidden)] pub fn is_interactive_engaged(&self) -> bool {
        self.interactive.is_some_and(|d| d.engaged)
    }

    #[inline]
    #[doc(hidden)] pub fn dismiss_requested(&self) -> bool {
        self.dismiss_requested
    }

    #[inline]
    #[doc(hidden)] pub fn request_dismiss(&mut self) {
        self.dismiss_requested = true;
    }

    #[inline]
    #[doc(hidden)] pub fn take_dismiss_request(&mut self) -> bool {
        std::mem::replace(&mut self.dismiss_requested, false)
    }

    #[inline]
    #[doc(hidden)] pub fn interactive_mode(&self) -> InteractiveKeyboardMode {
        self.mode
    }

    #[inline]
    #[doc(hidden)] pub fn set_interactive_mode(&mut self, mode: InteractiveKeyboardMode) {
        self.mode = mode;
        if mode != InteractiveKeyboardMode::HostDriven {
            self.pending_command = None;
        }
    }

    #[inline]
    #[doc(hidden)] pub fn take_interactive_command(&mut self) -> Option<InteractiveKeyboardCommand> {
        self.pending_command.take()
    }

    /// Applies a live host-reported keyboard inset sample (such as Android API 30+
    /// `WindowInsetsAnimation.Callback.onProgress`). While an interactive drag is engaged in
    /// [`InteractiveKeyboardMode::HostDriven`], this keeps `current` aligned with the real OS
    /// keyboard without aborting the in-flight drag or overwriting its settled `target`.
    #[doc(hidden)] pub fn set_host_sample(&mut self, points: f32) -> bool {
        if self.mode == InteractiveKeyboardMode::HostDriven && self.is_interactive_engaged() {
            let clean = sanitize_inset(points);
            if (self.current - clean).abs() <= 1e-4 {
                return false;
            }
            self.current = clean;
            return true;
        }
        self.set_immediate(points)
    }

    /// Sets the keyboard inset immediately, cancelling any in-flight animation or interactive drag.
    /// Returns whether `current` or `target` changed, or an active animation or engaged drag ended.
    #[doc(hidden)] pub fn set_immediate(&mut self, points: f32) -> bool {
        let clean = sanitize_inset(points);
        let had_anim = self.anim.take().is_some();
        let had_engaged = self.interactive.take().is_some_and(|d| d.engaged);
        if had_engaged {
            self.pending_command = None;
        }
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
    #[doc(hidden)] pub fn animate_to(
        &mut self,
        target: f32,
        duration_secs: f32,
        curve: KeyboardCurve,
        reduced_motion: bool,
    ) -> bool {
        let clean_target = sanitize_inset(target);
        let clean_dur = sanitize_duration(duration_secs);
        let had_engaged = self.interactive.take().is_some_and(|d| d.engaged);
        if had_engaged {
            self.pending_command = None;
        }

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
    #[doc(hidden)] pub fn step(&mut self, dt_secs: f64, reduced_motion: bool) -> (bool, bool) {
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
    #[doc(hidden)] pub fn begin_interactive(&mut self, y: f32, time: f64) -> bool {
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
    #[doc(hidden)] pub fn update_interactive(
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
        let was_engaged = drag.engaged;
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
        if self.mode == InteractiveKeyboardMode::HostDriven && (changed || !was_engaged) {
            self.pending_command = Some(InteractiveKeyboardCommand::Update { inset: next });
        }
        changed
    }

    /// Ends any active interactive drag, either committing dismissal or restoring the keyboard.
    #[doc(hidden)] pub fn end_interactive(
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
            if self.mode == InteractiveKeyboardMode::HostDriven {
                let duration_secs = if reduced_motion { 0.0 } else { dur };
                self.pending_command = Some(InteractiveKeyboardCommand::Finish {
                    dismiss: true,
                    duration_secs,
                });
            }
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
            if self.mode == InteractiveKeyboardMode::HostDriven {
                let duration_secs = if reduced_motion { 0.0 } else { dur };
                self.pending_command = Some(InteractiveKeyboardCommand::Finish {
                    dismiss: false,
                    duration_secs,
                });
            }
            InteractiveEndOutcome::Restored
        }
    }

}
