//! Explicit state machine (`rune::machine`) for focused text-caret blinking and smooth pulsing.
//!
//! A focused text field (or `El::caret_browsing(true)` selectable text) paints its caret solid on
//! focus and after every edit, caret move, selection change, IME update, or window refocus. While
//! idle in an active window (`window_focused == Some(true)`) or a visible non-activating overlay
//! (`KeyPolicy::None`) with blinking enabled by both the OS and the element, and a collapsed
//! non-composing caret:
//! - Hard blink (`BlinkMode::Hard`) alternates between `Visible` and `Hidden` at the platform's
//!   on/off periods (including under reduced motion, since each OS exposes a dedicated cursor-blink
//!   setting), requesting one render-side wake per transition (`BlinkEffect::WakeAt`).
//! - Smooth pulse (`BlinkMode::Pulse`, configured via `CaretStyle::pulse`) eases opacity with a
//!   cosine curve in `[PULSE_MIN_ALPHA, 1.0]` driven continuously without view rebuilds, and stays
//!   solid when reduced motion is enabled.
//!
//! Both modes rest solid after `IDLE_TIMEOUT_SECS` so a forgotten window stops waking/drawing.

use std::hash::{Hash, Hasher};

use rune_core::machine::{Attempt, Effects, Seq};

use crate::NodeId;
use crate::platform::caret_blink::CaretBlinkTiming;

/// Seconds of caret inactivity after which blinking/pulsing rests solid so a forgotten window
/// stops waking or animating.
#[doc(hidden)] pub use rune_core::runtime_pods::caret_blink::{
    DEFAULT_IDLE_TIMEOUT_SECS as IDLE_TIMEOUT_SECS, idle_timeout_secs,
};
/// Minimum opacity reached at the midpoint (`period * 0.5`) of a smooth caret pulse.
#[doc(hidden)] pub const PULSE_MIN_ALPHA: f32 = 0.15;
const EPS: f64 = 1e-9;

/// Cosine-eased pulse opacity in `[PULSE_MIN_ALPHA, 1.0]`: starts at `1.0` when `elapsed == 0.0`,
/// reaches `PULSE_MIN_ALPHA` at `elapsed == period * 0.5`, and returns smoothly to `1.0` at
/// `elapsed == period`.
#[inline]
#[doc(hidden)] pub fn pulse_alpha(elapsed: f64, period: f64) -> f32 {
    if !elapsed.is_finite() || !period.is_finite() || period <= 0.0 {
        return 1.0;
    }
    let e = elapsed.max(0.0);
    let phase = e.rem_euclid(period) / period;
    let wave = 0.5 * (1.0 + (phase * std::f64::consts::TAU).cos());
    let min = f64::from(PULSE_MIN_ALPHA);
    (min + (1.0 - min) * wave).clamp(min, 1.0) as f32
}

/// How an eligible focused caret animates while idle.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum BlinkMode {
    /// Discrete on/off blink using the platform timing (one wake per toggle, zero continuous frames).
    Hard(CaretBlinkTiming),
    /// Smooth cosine opacity pulse with full-cycle duration `period` in seconds.
    Pulse { period: f64 },
}

/// Lightweight O(1) fingerprint of an active caret so focus switches, edits, caret moves, and
/// selection changes restart the blink/pulse cycle to full opacity without scanning long drafts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub struct CaretFingerprint {
    #[doc(hidden)] pub node: NodeId,
    #[doc(hidden)] pub anchor: usize,
    #[doc(hidden)] pub focus: usize,
    #[doc(hidden)] pub upstream: bool,
    #[doc(hidden)] pub text_len: usize,
    #[doc(hidden)] pub around_hash: u64,
    #[doc(hidden)] pub extra_hash: u64,
}

impl CaretFingerprint {
    /// Fingerprint for a focused `text_input` node.
    #[doc(hidden)] pub fn for_input(node: NodeId, edit: &crate::TextEdit) -> Self {
        let focus = edit.focus.min(edit.text.len());
        let bytes = edit.text.as_bytes();
        let lo = focus.saturating_sub(8);
        let hi = focus.saturating_add(8).min(bytes.len());
        let mut around = rune_motion::Fx::default();
        bytes[lo..hi].hash(&mut around);
        let extra_hash = if edit.has_extra_carets() {
            let mut h = rune_motion::Fx::default();
            for (sa, sf, aff) in edit.secondary_carets() {
                (sa, sf, matches!(aff, rune_core::Affinity::Upstream)).hash(&mut h);
            }
            h.finish()
        } else {
            0
        };
        Self {
            node,
            anchor: edit.anchor,
            focus: edit.focus,
            upstream: matches!(edit.affinity, rune_core::Affinity::Upstream),
            text_len: edit.text.len(),
            around_hash: around.finish(),
            extra_hash,
        }
    }

    /// Fingerprint for a collapsed `El::caret_browsing(true)` caret.
    #[doc(hidden)] pub fn for_browse(node: NodeId, byte: usize, affinity: crate::text::Affinity) -> Self {
        Self {
            node,
            anchor: byte,
            focus: byte,
            upstream: matches!(affinity, crate::text::Affinity::Upstream),
            text_len: 0,
            around_hash: 0,
            extra_hash: 0,
        }
    }
}

/// Explicit phase of the caret blink/pulse state machine.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum BlinkState {
    /// No blinking or pulsing caret is active (unfocused, headless, OS blink disabled,
    /// `CaretStyle::pulse` under reduced motion, `El::caret_blink(false)`, range selection, IME
    /// composing, or caret clipped out).
    #[default]
    Inactive,
    /// Hard blink: caret is painted visible; flips to `Hidden` (or `Resting`) at `due`.
    Visible {
        target: CaretFingerprint,
        started: f64,
        attempt: Attempt,
        due: f64,
    },
    /// Hard blink: caret is hidden in the off phase; flips to `Visible` (or `Resting`) at `due`.
    Hidden {
        target: CaretFingerprint,
        started: f64,
        attempt: Attempt,
        due: f64,
    },
    /// Smooth pulse (`CaretStyle::pulse`): opacity animates continuously with cosine easing.
    Pulsing {
        target: CaretFingerprint,
        started: f64,
        period: f64,
        alpha: f32,
    },
    /// Caret was idle for `IDLE_TIMEOUT_SECS` and rests solid with zero wakes until `target`
    /// changes or explicit activity arrives.
    Resting {
        target: CaretFingerprint,
    },
}

/// Inputs to [`CaretBlink::step`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum BlinkEvent {
    /// User or focus activity (typing, caret navigation, click, focus move, window refocus).
    Activity,
    /// Window lost focus, hid, or no blinking-eligible caret was painted this frame.
    Deactivate,
    /// A blinking- or pulsing-eligible caret is being painted at `now` with `target` and `mode`.
    Observe {
        target: CaretFingerprint,
        mode: BlinkMode,
        now: f64,
    },
    /// Frame clock reached `now` for the armed timer `attempt` (hard blink only).
    Tick {
        attempt: Attempt,
        now: f64,
        timing: CaretBlinkTiming,
    },
}

/// Effects returned by [`CaretBlink::step`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum BlinkEffect {
    /// Ask the runtime to wake at logical clock `due` without rebuilding the view.
    WakeAt(f64),
}

enum Phase {
    Visible { due: f64 },
    Hidden { due: f64 },
    Resting,
}

fn sample_phase(started: f64, now: f64, timing: CaretBlinkTiming, timeout: f64) -> Phase {
    let elapsed = (now - started).max(0.0);
    if elapsed + EPS >= timeout {
        return Phase::Resting;
    }
    let period = timing.on + timing.off;
    let idle_at = started + timeout;
    let cycles = ((elapsed + EPS) / period).floor();
    let cycle_start = started + cycles * period;
    let pos = (now - cycle_start).max(0.0);
    if pos + EPS < timing.on {
        Phase::Visible { due: (cycle_start + timing.on).min(idle_at) }
    } else {
        Phase::Hidden { due: (cycle_start + period).min(idle_at) }
    }
}

/// Focused-caret blink/pulse state machine owned by `TextInputState`.
#[derive(Clone, Copy, Debug, Default)]
#[doc(hidden)] pub struct CaretBlink {
    seq: Seq,
    #[doc(hidden)] pub state: BlinkState,
}

impl CaretBlink {
    /// Pure state transition returning wake effects instead of performing them directly.
    #[doc(hidden)] pub fn step(&mut self, event: BlinkEvent) -> Effects<BlinkEffect> {
        self.step_with_timeout(event, idle_timeout_secs())
    }

    /// Like [`Self::step`], with an explicit idle timeout in seconds (`0.0` rests immediately,
    /// [`f64::INFINITY`] never rests).
    #[doc(hidden)] pub fn step_with_timeout(&mut self, event: BlinkEvent, timeout: f64) -> Effects<BlinkEffect> {
        match event {
            BlinkEvent::Activity | BlinkEvent::Deactivate => {
                self.state = BlinkState::Inactive;
                Effects::none()
            }
            BlinkEvent::Observe { target, mode, now } => {
                if !now.is_finite() {
                    self.state = BlinkState::Inactive;
                    return Effects::none();
                }
                match mode {
                    BlinkMode::Hard(timing) => {
                        if !timing.on.is_finite() || !timing.off.is_finite() || timing.on <= 0.0 || timing.off <= 0.0 {
                            self.state = BlinkState::Inactive;
                            return Effects::none();
                        }
                        match self.state {
                            BlinkState::Resting { target: prev } if prev == target => Effects::none(),
                            BlinkState::Visible { target: prev, started, attempt, due }
                                if prev == target && now + EPS >= started =>
                            {
                                self.advance_to(target, started, now, timing, timeout, Some((true, attempt, due)))
                            }
                            BlinkState::Hidden { target: prev, started, attempt, due }
                                if prev == target && now + EPS >= started =>
                            {
                                self.advance_to(target, started, now, timing, timeout, Some((false, attempt, due)))
                            }
                            _ => self.start_visible(target, now, timing, timeout),
                        }
                    }
                    BlinkMode::Pulse { period } => {
                        if !period.is_finite() || period <= 0.0 {
                            self.state = BlinkState::Inactive;
                            return Effects::none();
                        }
                        match self.state {
                            BlinkState::Resting { target: prev } if prev == target => Effects::none(),
                            BlinkState::Pulsing { target: prev, started, period: prev_period, .. }
                                if prev == target && (prev_period - period).abs() <= EPS && now + EPS >= started =>
                            {
                                self.advance_pulse(target, started, now, period, timeout);
                                Effects::none()
                            }
                            _ => {
                                if timeout <= EPS {
                                    self.state = BlinkState::Resting { target };
                                } else {
                                    self.state = BlinkState::Pulsing { target, started: now, period, alpha: 1.0 };
                                }
                                Effects::none()
                            }
                        }
                    }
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
                        self.advance_to(target, started, now, timing, timeout, None)
                    }
                    _ => Effects::none(),
                }
            }
        }
    }

    fn start_visible(&mut self, target: CaretFingerprint, now: f64, timing: CaretBlinkTiming, timeout: f64) -> Effects<BlinkEffect> {
        if timeout <= EPS {
            self.state = BlinkState::Resting { target };
            return Effects::none();
        }
        let due = (now + timing.on).min(now + timeout);
        let attempt = self.seq.next();
        self.state = BlinkState::Visible { target, started: now, attempt, due };
        Effects::one(BlinkEffect::WakeAt(due))
    }

    fn advance_pulse(&mut self, target: CaretFingerprint, started: f64, now: f64, period: f64, timeout: f64) {
        let elapsed = (now - started).max(0.0);
        if elapsed + EPS >= timeout {
            self.state = BlinkState::Resting { target };
            return;
        }
        let alpha = pulse_alpha(elapsed, period);
        self.state = BlinkState::Pulsing { target, started, period, alpha };
    }

    fn advance_to(
        &mut self,
        target: CaretFingerprint,
        started: f64,
        now: f64,
        timing: CaretBlinkTiming,
        timeout: f64,
        existing: Option<(bool, Attempt, f64)>,
    ) -> Effects<BlinkEffect> {
        match sample_phase(started, now, timing, timeout) {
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
    /// `Pulsing`, or `Resting`; `false` only during the hard-blink `Hidden` phase).
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn is_visible(&self) -> bool {
        !matches!(self.state, BlinkState::Hidden { .. })
    }

    /// Opacity multiplier in `[0.0, 1.0]` for the caret in the current state: `1.0` when solid,
    /// `Visible`, or `Resting`; `0.0` during hard-blink `Hidden`; cosine-eased
    /// `[PULSE_MIN_ALPHA, 1.0]` while `Pulsing`.
    #[inline]
    #[doc(hidden)] pub fn alpha(&self) -> f32 {
        match self.state {
            BlinkState::Inactive | BlinkState::Visible { .. } | BlinkState::Resting { .. } => 1.0,
            BlinkState::Hidden { .. } => 0.0,
            BlinkState::Pulsing { alpha, .. } => alpha,
        }
    }

    /// Whether a smooth pulse animation is actively running this frame (requesting continuous
    /// render-side repaints without view commits).
    #[inline]
    #[doc(hidden)] pub fn is_pulsing(&self) -> bool {
        matches!(self.state, BlinkState::Pulsing { .. })
    }

    /// Active smooth pulse parameters `(target, started, period)` when currently `Pulsing`.
    #[inline]
    #[doc(hidden)] pub fn pulsing_state(&self) -> Option<(CaretFingerprint, f64, f64)> {
        match self.state {
            BlinkState::Pulsing { target, started, period, .. } => Some((target, started, period)),
            _ => None,
        }
    }

    /// Active hard-blink parameters `(target, started)` when currently `Visible` or `Hidden`.
    #[inline]
    #[doc(hidden)] pub fn hard_state(&self) -> Option<(CaretFingerprint, f64)> {
        match self.state {
            BlinkState::Visible { target, started, .. }
            | BlinkState::Hidden { target, started, .. } => Some((target, started)),
            _ => None,
        }
    }

    /// Purely computes the next hard-blink opacity (`1.0` or `0.0`) and optional next wake
    /// deadline at `now` for `(target, expected_started, timing)`. Returns `Some((1.0, None))`
    /// when transitioning to or resting at `Resting` after `IDLE_TIMEOUT_SECS`, and `None` when
    /// an ordinary frame is needed (state mismatch, activity reset, or backwards clock).
    #[inline]
    #[doc(hidden)] pub fn peek_hard_step(
        &self,
        target: CaretFingerprint,
        expected_started: f64,
        timing: CaretBlinkTiming,
        now: f64,
    ) -> Option<(f32, Option<f64>)> {
        if !now.is_finite()
            || !timing.on.is_finite()
            || !timing.off.is_finite()
            || timing.on <= 0.0
            || timing.off <= 0.0
        {
            return None;
        }
        match self.state {
            BlinkState::Visible { target: prev, started, .. }
            | BlinkState::Hidden { target: prev, started, .. }
                if prev == target
                    && (started - expected_started).abs() <= EPS
                    && now + EPS >= started =>
            {
                match sample_phase(started, now, timing, idle_timeout_secs()) {
                    Phase::Visible { due } => Some((1.0, Some(due))),
                    Phase::Hidden { due } => Some((0.0, Some(due))),
                    Phase::Resting => Some((1.0, None)),
                }
            }
            BlinkState::Resting { target: prev }
                if prev == target
                    && now + EPS >= expected_started
                    && (now - expected_started).max(0.0) + EPS >= idle_timeout_secs() =>
            {
                Some((1.0, None))
            }
            _ => None,
        }
    }

    /// Purely computes the next smooth pulse opacity at `now` for `(target, period)` if the
    /// machine is still in `Pulsing` and has not reached `IDLE_TIMEOUT_SECS`; returns `None` when
    /// an ordinary frame is needed (state mismatch, backwards clock, or idle-timeout transition to
    /// `Resting`).
    #[inline]
    #[doc(hidden)] pub fn peek_pulse_alpha(
        &self,
        target: CaretFingerprint,
        expected_started: f64,
        period: f64,
        now: f64,
    ) -> Option<f32> {
        if !now.is_finite() || !period.is_finite() || period <= 0.0 {
            return None;
        }
        let BlinkState::Pulsing { target: prev, started, period: prev_period, .. } = self.state else {
            return None;
        };
        if prev != target
            || (started - expected_started).abs() > EPS
            || (prev_period - period).abs() > EPS
            || now + EPS < started
        {
            return None;
        }
        let elapsed = (now - started).max(0.0);
        if elapsed + EPS >= idle_timeout_secs() {
            return None;
        }
        Some(pulse_alpha(elapsed, period))
    }

    /// Whether `node` is the currently tracked blinking/pulsing caret target (so `CacheLayer`
    /// keeps it live).
    #[inline]
    #[doc(hidden)] pub fn is_target_node(&self, node: NodeId) -> bool {
        match self.state {
            BlinkState::Visible { target, .. }
            | BlinkState::Hidden { target, .. }
            | BlinkState::Pulsing { target, .. }
            | BlinkState::Resting { target } => target.node == node,
            BlinkState::Inactive => false,
        }
    }

    /// Currently armed discrete blink timer `(attempt, due)`, or `None` when inactive, pulsing,
    /// or resting.
    #[inline]
    #[doc(hidden)] pub fn due(&self) -> Option<(Attempt, f64)> {
        match self.state {
            BlinkState::Visible { attempt, due, .. } | BlinkState::Hidden { attempt, due, .. } => Some((attempt, due)),
            BlinkState::Inactive | BlinkState::Pulsing { .. } | BlinkState::Resting { .. } => None,
        }
    }

    /// Resets any active or resting blink/pulse on user or focus activity.
    #[inline]
    #[doc(hidden)] pub fn activity(&mut self) {
        self.step(BlinkEvent::Activity);
    }

    /// Deactivates blinking/pulsing when no eligible caret is active.
    #[inline]
    #[doc(hidden)] pub fn deactivate(&mut self) {
        self.step(BlinkEvent::Deactivate);
    }

    /// Advances an armed hard-blink timer if `now` has reached its deadline.
    #[inline]
    #[doc(hidden)] pub fn tick_if_due(&mut self, now: f64, timing: Option<CaretBlinkTiming>) {
        if let (Some((attempt, due)), Some(timing)) = (self.due(), timing)
            && now + EPS >= due
        {
            self.step(BlinkEvent::Tick { attempt, now, timing });
        }
    }

    /// Hash of the discrete visible blink phase and target fingerprint (used by idle-paint skip
    /// to detect any hard-blink flip or target change without allocating).
    #[inline]
    #[doc(hidden)] pub fn paint_stamp(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = rune_motion::Fx::default();
        match self.state {
            BlinkState::Inactive => h.write_u8(0),
            BlinkState::Visible { target, attempt, .. } => {
                h.write_u8(1);
                (target.node.0, target.anchor, target.focus, target.upstream, target.text_len, target.around_hash, target.extra_hash, attempt).hash(&mut h);
            }
            BlinkState::Hidden { target, attempt, .. } => {
                h.write_u8(2);
                (target.node.0, target.anchor, target.focus, target.upstream, target.text_len, target.around_hash, target.extra_hash, attempt).hash(&mut h);
            }
            BlinkState::Pulsing { target, alpha, .. } => {
                h.write_u8(3);
                (target.node.0, target.anchor, target.focus, alpha.to_bits()).hash(&mut h);
            }
            BlinkState::Resting { target } => {
                h.write_u8(4);
                (target.node.0, target.anchor, target.focus, target.upstream, target.text_len, target.around_hash, target.extra_hash).hash(&mut h);
            }
        }
        h.finish()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn state(&self) -> BlinkState {
        self.state
    }
}

impl super::super::RuntimeCore {
    /// Whether this runtime treats the window as active for drawing focused text carets and
    /// active selection styling: a regular or key-taking window unless natively blurred, or a
    /// non-activating (`KeyPolicy::None`) overlay that intentionally never takes OS focus.
    #[inline]
    #[doc(hidden)] pub fn caret_window_focused(&self) -> bool {
        self.host.nonactivating_overlay || self.host.window_focused != Some(false)
    }

    /// Whether this runtime's window and visibility state permit discrete caret blinking:
    /// either natively focused (`window_focused == Some(true)`) or a non-activating
    /// (`KeyPolicy::None`) overlay, while visible (`live.visible()`) with positive time scale.
    /// Hard blinking follows the platform's own cursor-blink setting even under reduced motion;
    /// smooth `CaretStyle::pulse` additionally requires `!self.reduced_motion`. Headless runtimes
    /// and unfocused regular/key-taking windows stay steady with zero wakes.
    #[inline]
    #[doc(hidden)] pub fn caret_blink_eligible(&self) -> bool {
        (self.host.window_focused == Some(true) || self.host.nonactivating_overlay)
            && self.frame.live.visible()
            && self.time_scale > 0.0
    }

    /// Steps the caret blink/pulse state machine for an on-screen caret and schedules its next
    /// discrete render-side wake when hard blinking is active (smooth pulse drives continuous
    /// frames via `CaretBlink::is_pulsing()`). Returns the opacity multiplier in `[0.0, 1.0]`
    /// (`0.0` means hidden this frame).
    #[doc(hidden)] pub fn caret_blink_alpha(
        &mut self,
        target: CaretFingerprint,
        allow_blink: bool,
        pulse: Option<std::time::Duration>,
    ) -> f32 {
        let mode = (allow_blink && self.caret_blink_eligible())
            .then_some(self.host.system_caret_blink)
            .flatten()
            .and_then(|timing| match pulse {
                Some(period) if !period.is_zero() => {
                    (!self.reduced_motion).then(|| BlinkMode::Pulse { period: period.as_secs_f64() })
                }
                _ => Some(BlinkMode::Hard(timing)),
            });
        let Some(mode) = mode else {
            return 1.0;
        };
        self.paint.caret_blink_seen = true;
        let now = self.clock;
        for effect in self.edit.caret_blink.step(BlinkEvent::Observe { target, mode, now }) {
            match effect {
                BlinkEffect::WakeAt(due) => self.wake_for_caret_blink(due),
            }
        }
        self.edit.caret_blink.alpha()
    }
}
