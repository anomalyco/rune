//! Explicit state machine (`rune::machine`) for focused text-caret blinking.
//!
//! A focused text field (or `El::caret_browsing(true)` selectable text) paints its caret solid on
//! focus and after every edit, caret move, selection change, IME update, or window refocus. While
//! idle in an active window (`window_focused == Some(true)`) or a visible non-activating overlay
//! (`KeyPolicy::None`) with reduced motion off, blinking
//! enabled by both the OS and the element, and a collapsed non-composing caret, it alternates
//! between `Visible` and `Hidden` at the platform's on/off periods, requesting one render-side
//! wake per transition (`BlinkEffect::WakeAt`) and resting solid after `IDLE_TIMEOUT_SECS` so a
//! forgotten window stops waking.

use std::hash::{Hash, Hasher};

use rune_core::machine::{Attempt, Effects, Seq};

use crate::NodeId;
use crate::platform::caret_blink::CaretBlinkTiming;

/// Seconds of caret inactivity after which blinking rests solid so a forgotten window stops waking.
pub(crate) const IDLE_TIMEOUT_SECS: f64 = 60.0;
const EPS: f64 = 1e-9;

/// Lightweight O(1) fingerprint of an active caret so focus switches, edits, caret moves, and
/// selection changes restart the blink cycle to visible without scanning long drafts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CaretFingerprint {
    pub(crate) node: NodeId,
    pub(crate) anchor: usize,
    pub(crate) focus: usize,
    pub(crate) upstream: bool,
    pub(crate) text_len: usize,
    pub(crate) around_hash: u64,
    pub(crate) extra_hash: u64,
}

impl CaretFingerprint {
    /// Fingerprint for a focused `text_input` node.
    pub(crate) fn for_input(node: NodeId, edit: &crate::TextEdit) -> Self {
        let focus = edit.focus.min(edit.text.len());
        let bytes = edit.text.as_bytes();
        let lo = focus.saturating_sub(8);
        let hi = focus.saturating_add(8).min(bytes.len());
        let mut around = rune_motion::Fx::default();
        bytes[lo..hi].hash(&mut around);
        let extra_hash = if edit.has_extra_carets() {
            let mut h = rune_motion::Fx::default();
            for (sa, sf, aff) in edit.secondary_carets() {
                (sa, sf, matches!(aff, parley::Affinity::Upstream)).hash(&mut h);
            }
            h.finish()
        } else {
            0
        };
        Self {
            node,
            anchor: edit.anchor,
            focus: edit.focus,
            upstream: matches!(edit.affinity, parley::Affinity::Upstream),
            text_len: edit.text.len(),
            around_hash: around.finish(),
            extra_hash,
        }
    }

    /// Fingerprint for a collapsed `El::caret_browsing(true)` caret.
    pub(crate) fn for_browse(node: NodeId, byte: usize, affinity: parley::Affinity) -> Self {
        Self {
            node,
            anchor: byte,
            focus: byte,
            upstream: matches!(affinity, parley::Affinity::Upstream),
            text_len: 0,
            around_hash: 0,
            extra_hash: 0,
        }
    }
}

/// Explicit phase of the caret blink state machine.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum BlinkState {
    /// No blinking caret is active (unfocused, headless, reduced motion, OS blink disabled,
    /// `El::caret_blink(false)`, range selection, IME composing, or caret clipped out of view).
    #[default]
    Inactive,
    /// Caret is painted visible; flips to `Hidden` (or `Resting`) at `due`.
    Visible {
        target: CaretFingerprint,
        started: f64,
        attempt: Attempt,
        due: f64,
    },
    /// Caret is hidden in the off phase; flips to `Visible` (or `Resting`) at `due`.
    Hidden {
        target: CaretFingerprint,
        started: f64,
        attempt: Attempt,
        due: f64,
    },
    /// Caret was idle for `IDLE_TIMEOUT_SECS` and rests solid with zero wakes until `target`
    /// changes or explicit activity arrives.
    Resting {
        target: CaretFingerprint,
    },
}

/// Inputs to [`CaretBlink::step`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum BlinkEvent {
    /// User or focus activity (typing, caret navigation, click, focus move, window refocus).
    Activity,
    /// Window lost focus, hid, or no blinking-eligible caret was painted this frame.
    Deactivate,
    /// A blinking-eligible caret is being painted at `now` with `target` and `timing`.
    Observe {
        target: CaretFingerprint,
        timing: CaretBlinkTiming,
        now: f64,
    },
    /// Frame clock reached `now` for the armed timer `attempt`.
    Tick {
        attempt: Attempt,
        now: f64,
        timing: CaretBlinkTiming,
    },
}

/// Effects returned by [`CaretBlink::step`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum BlinkEffect {
    /// Ask the runtime to wake at logical clock `due` without rebuilding the view.
    WakeAt(f64),
}

enum Phase {
    Visible { due: f64 },
    Hidden { due: f64 },
    Resting,
}

fn sample_phase(started: f64, now: f64, timing: CaretBlinkTiming) -> Phase {
    let elapsed = (now - started).max(0.0);
    if elapsed + EPS >= IDLE_TIMEOUT_SECS {
        return Phase::Resting;
    }
    let period = timing.on + timing.off;
    let idle_at = started + IDLE_TIMEOUT_SECS;
    let cycles = ((elapsed + EPS) / period).floor();
    let cycle_start = started + cycles * period;
    let pos = (now - cycle_start).max(0.0);
    if pos + EPS < timing.on {
        Phase::Visible { due: (cycle_start + timing.on).min(idle_at) }
    } else {
        Phase::Hidden { due: (cycle_start + period).min(idle_at) }
    }
}

/// Focused-caret blink state machine owned by `TextInputState`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CaretBlink {
    seq: Seq,
    state: BlinkState,
}

impl CaretBlink {
    /// Pure state transition returning wake effects instead of performing them directly.
    pub(crate) fn step(&mut self, event: BlinkEvent) -> Effects<BlinkEffect> {
        match event {
            BlinkEvent::Activity | BlinkEvent::Deactivate => {
                self.state = BlinkState::Inactive;
                Effects::none()
            }
            BlinkEvent::Observe { target, timing, now } => {
                if !now.is_finite() || !timing.on.is_finite() || !timing.off.is_finite() || timing.on <= 0.0 || timing.off <= 0.0 {
                    self.state = BlinkState::Inactive;
                    return Effects::none();
                }
                match self.state {
                    BlinkState::Resting { target: prev } if prev == target => Effects::none(),
                    BlinkState::Visible { target: prev, started, attempt, due }
                        if prev == target && now + EPS >= started =>
                    {
                        self.advance_to(target, started, now, timing, Some((true, attempt, due)))
                    }
                    BlinkState::Hidden { target: prev, started, attempt, due }
                        if prev == target && now + EPS >= started =>
                    {
                        self.advance_to(target, started, now, timing, Some((false, attempt, due)))
                    }
                    _ => self.start_visible(target, now, timing),
                }
            }
            BlinkEvent::Tick { attempt, now, timing } => {
                if !now.is_finite() || !timing.on.is_finite() || !timing.off.is_finite() || timing.on <= 0.0 || timing.off <= 0.0 {
                    return Effects::none();
                }
                match self.state {
                    BlinkState::Visible { target, started, attempt: a, due }
                    | BlinkState::Hidden { target, started, attempt: a, due }
                        if a == attempt && now + EPS >= due =>
                    {
                        self.advance_to(target, started, now, timing, None)
                    }
                    _ => Effects::none(),
                }
            }
        }
    }

    fn start_visible(&mut self, target: CaretFingerprint, now: f64, timing: CaretBlinkTiming) -> Effects<BlinkEffect> {
        let due = (now + timing.on).min(now + IDLE_TIMEOUT_SECS);
        let attempt = self.seq.next();
        self.state = BlinkState::Visible { target, started: now, attempt, due };
        Effects::one(BlinkEffect::WakeAt(due))
    }

    fn advance_to(
        &mut self,
        target: CaretFingerprint,
        started: f64,
        now: f64,
        timing: CaretBlinkTiming,
        existing: Option<(bool, Attempt, f64)>,
    ) -> Effects<BlinkEffect> {
        match sample_phase(started, now, timing) {
            Phase::Visible { due } => {
                let attempt = match existing {
                    Some((true, prev_attempt, prev_due)) if (prev_due - due).abs() <= EPS => prev_attempt,
                    _ => self.seq.next(),
                };
                self.state = BlinkState::Visible { target, started, attempt, due };
                Effects::one(BlinkEffect::WakeAt(due))
            }
            Phase::Hidden { due } => {
                let attempt = match existing {
                    Some((false, prev_attempt, prev_due)) if (prev_due - due).abs() <= EPS => prev_attempt,
                    _ => self.seq.next(),
                };
                self.state = BlinkState::Hidden { target, started, attempt, due };
                Effects::one(BlinkEffect::WakeAt(due))
            }
            Phase::Resting => {
                self.state = BlinkState::Resting { target };
                Effects::none()
            }
        }
    }

    /// Whether the caret should be painted in the current state (`true` when solid, `Visible`,
    /// or `Resting`; `false` only during the `Hidden` blink phase).
    #[inline]
    pub(crate) fn is_visible(&self) -> bool {
        !matches!(self.state, BlinkState::Hidden { .. })
    }

    /// Whether `node` is the currently tracked blinking caret target (so `CacheLayer` keeps it live).
    #[inline]
    pub(crate) fn is_target_node(&self, node: NodeId) -> bool {
        match self.state {
            BlinkState::Visible { target, .. }
            | BlinkState::Hidden { target, .. }
            | BlinkState::Resting { target } => target.node == node,
            BlinkState::Inactive => false,
        }
    }

    /// Currently armed timer `(attempt, due)`, or `None` when inactive or resting.
    #[inline]
    pub(crate) fn due(&self) -> Option<(Attempt, f64)> {
        match self.state {
            BlinkState::Visible { attempt, due, .. } | BlinkState::Hidden { attempt, due, .. } => Some((attempt, due)),
            BlinkState::Inactive | BlinkState::Resting { .. } => None,
        }
    }

    /// Resets any active or resting blink on user or focus activity.
    #[inline]
    pub(crate) fn activity(&mut self) {
        let _ = self.step(BlinkEvent::Activity);
    }

    /// Deactivates blinking when no blinking-eligible caret is active.
    #[inline]
    pub(crate) fn deactivate(&mut self) {
        let _ = self.step(BlinkEvent::Deactivate);
    }

    /// Advances an armed blink timer if `now` has reached its deadline.
    #[inline]
    pub(crate) fn tick_if_due(&mut self, now: f64, timing: Option<CaretBlinkTiming>) {
        if let (Some((attempt, due)), Some(timing)) = (self.due(), timing)
            && now + EPS >= due
        {
            let _ = self.step(BlinkEvent::Tick { attempt, now, timing });
        }
    }

    #[cfg(test)]
    pub(crate) fn state(&self) -> BlinkState {
        self.state
    }
}

impl super::super::RuntimeCore {
    /// Whether this runtime treats the window as active for drawing focused text carets and
    /// active selection styling: a regular or key-taking window unless natively blurred, or a
    /// non-activating (`KeyPolicy::None`) overlay that intentionally never takes OS focus.
    #[inline]
    pub(in crate::runtime) fn caret_window_focused(&self) -> bool {
        self.host.nonactivating_overlay || self.host.window_focused != Some(false)
    }

    /// Whether this runtime's window and visibility state permit caret blinking: either natively
    /// focused (`window_focused == Some(true)`) or a non-activating (`KeyPolicy::None`) overlay,
    /// while visible (`live.visible()`) with reduced motion off and positive time scale. Headless
    /// runtimes and unfocused regular/key-taking windows stay steady with zero wakes.
    #[inline]
    pub(in crate::runtime) fn caret_blink_eligible(&self) -> bool {
        (self.host.window_focused == Some(true) || self.host.nonactivating_overlay)
            && self.frame.live.visible()
            && !self.reduced_motion
            && self.time_scale > 0.0
    }

    /// Steps the caret blink state machine for an on-screen caret and schedules its next
    /// render-side wake when blinking is active. Returns whether the caret should paint this frame.
    pub(in crate::runtime) fn caret_blink_visible(&mut self, target: CaretFingerprint, allow_blink: bool) -> bool {
        let timing = (allow_blink && self.caret_blink_eligible())
            .then_some(self.host.system_caret_blink)
            .flatten();
        let Some(timing) = timing else {
            return true;
        };
        self.paint.caret_blink_seen = true;
        let now = self.clock;
        for effect in self.edit.caret_blink.step(BlinkEvent::Observe { target, timing, now }) {
            match effect {
                BlinkEffect::WakeAt(due) => self.wake_for_clock(due),
            }
        }
        self.edit.caret_blink.is_visible()
    }
}

#[cfg(test)]
#[path = "blink_tests.rs"]
mod tests;
