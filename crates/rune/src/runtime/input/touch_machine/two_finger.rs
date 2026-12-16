//! Two-finger midpoint pan, pinch, and rotation channel state machines and post-pinch quiescence.
use crate::GesturePhase;
use crate::machine::Effects;

use super::{
    Contact, MIN_SPAN, PAN_SLOP, ROTATE_SLOP_DEG, SPAN_SLOP, TouchEffect, finger_angle_deg,
    midpoint, span, wrap_deg,
};

/// Which two-finger gesture channels have a live, allowed handler under the initial midpoint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::runtime::input) struct TwoFingerTargets {
    pub(in crate::runtime::input) wheel: bool,
    pub(in crate::runtime::input) magnify: bool,
    pub(in crate::runtime::input) rotate: bool,
}

impl TwoFingerTargets {
    #[inline]
    pub(in crate::runtime::input) const fn any(self) -> bool { self.wheel || self.magnify || self.rotate }
}

/// Per-channel recognition phase for two-finger midpoint pan (`El::on_wheel`, `touch: true`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime::input) enum PanChannel {
    /// No `on_wheel` handler lay under the initial midpoint.
    Disabled,
    /// Waiting for midpoint displacement `> PAN_SLOP`, or for `pinch` to begin.
    Armed,
    /// `Began` was emitted; `prev_mid` is the last emitted midpoint.
    Active { prev_mid: (f32, f32) },
}

/// Per-channel recognition phase for two-finger pinch (`El::on_magnify`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime::input) enum PinchChannel {
    /// No `on_magnify` handler lay under the initial midpoint.
    Disabled,
    /// Waiting for `|span - initial_span| > SPAN_SLOP` before emitting `Began`.
    Armed { initial_span: f32 },
    /// `Began` was emitted; `prev_span` is the last clamped span (`>= MIN_SPAN`).
    Active { prev_span: f32 },
}

/// Per-channel recognition phase for two-finger rotation (`El::on_rotate`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime::input) enum RotateChannel {
    /// No `on_rotate` handler lay under the initial midpoint.
    Disabled,
    /// Waiting for `span >= MIN_SPAN` and cumulative turn `> ROTATE_SLOP_DEG`.
    /// `anchored` is false until the fingers first separate to `MIN_SPAN`.
    Armed { anchored: bool, prev_angle: f32, cumulative: f32 },
    /// `Began` was emitted; `prev_angle` is the last valid finger-line angle (at `span >= MIN_SPAN`).
    Active { prev_angle: f32 },
}

type MakeEffect<T> = fn(T, (f32, f32), (f32, f32), GesturePhase, bool) -> TouchEffect;

#[inline]
fn finite_point(p: (f32, f32)) -> bool { p.0.is_finite() && p.1.is_finite() }

#[inline]
fn finite_or_zero(v: f32) -> f32 { if v.is_finite() { v } else { 0.0 } }

#[inline]
fn emit_wheel((dx, dy): (f32, f32), mid: (f32, f32), hit: (f32, f32), phase: GesturePhase, cancelled: bool) -> TouchEffect {
    TouchEffect::EmitTouchWheel { dx, dy, mid, hit, phase, cancelled }
}

#[inline]
fn emit_magnify(delta: f32, mid: (f32, f32), hit: (f32, f32), phase: GesturePhase, cancelled: bool) -> TouchEffect {
    TouchEffect::EmitMagnify { delta, mid, hit, phase, cancelled }
}

#[inline]
fn emit_rotate(degrees: f32, mid: (f32, f32), hit: (f32, f32), phase: GesturePhase, cancelled: bool) -> TouchEffect {
    TouchEffect::EmitRotate { degrees, mid, hit, phase, cancelled }
}

/// Two active fingers tracked together after cancelling any single-finger press/hold/pan.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime::input) struct TwoFinger {
    pub(in crate::runtime::input) first: Contact,
    pub(in crate::runtime::input) second: Contact,
    /// Midpoint where the two-finger gesture began; used to resolve `Began`'s handler chain
    /// even if the midpoint drifted slightly past an edge while crossing slop.
    pub(in crate::runtime::input) initial_mid: (f32, f32),
    /// Latest finite midpoint between the two fingers in window points.
    pub(in crate::runtime::input) mid: (f32, f32),
    pub(in crate::runtime::input) pan: PanChannel,
    pub(in crate::runtime::input) pinch: PinchChannel,
    pub(in crate::runtime::input) rotate: RotateChannel,
}

impl TwoFinger {
    pub(in crate::runtime::input) fn new(first: Contact, second: Contact, targets: TwoFingerTargets) -> Self {
        let initial_mid = midpoint(first.pos, second.pos);
        let initial_span = span(first.pos, second.pos);
        let pan = if targets.wheel { PanChannel::Armed } else { PanChannel::Disabled };
        let pinch = if targets.magnify { PinchChannel::Armed { initial_span } } else { PinchChannel::Disabled };
        let rotate = if targets.rotate {
            let angle = (initial_span.is_finite() && initial_span >= MIN_SPAN)
                .then(|| finger_angle_deg(first.pos, second.pos))
                .filter(|a| a.is_finite());
            RotateChannel::Armed { anchored: angle.is_some(), prev_angle: angle.unwrap_or(0.0), cumulative: 0.0 }
        } else {
            RotateChannel::Disabled
        };
        Self { first, second, initial_mid, mid: initial_mid, pan, pinch, rotate }
    }

    #[inline]
    fn emit_began_moved<T: Default>(&self, effects: &mut Effects<TouchEffect>, delta: T, make: MakeEffect<T>) {
        effects.push(make(T::default(), self.mid, self.initial_mid, GesturePhase::Began, false));
        effects.push(make(delta, self.mid, self.mid, GesturePhase::Moved, false));
    }

    #[inline]
    fn emit_moved<T>(&self, effects: &mut Effects<TouchEffect>, delta: T, make: MakeEffect<T>) {
        effects.push(make(delta, self.mid, self.mid, GesturePhase::Moved, false));
    }

    fn step_pan(&mut self, effects: &mut Effects<TouchEffect>) {
        match self.pan {
            PanChannel::Disabled => {}
            PanChannel::Armed => {
                let (dx0, dy0) = (self.mid.0 - self.initial_mid.0, self.mid.1 - self.initial_mid.1);
                let dist = dx0.hypot(dy0);
                if !dist.is_finite() || dist <= PAN_SLOP { return; }
                let scale = (dist - PAN_SLOP) / dist;
                self.pan = PanChannel::Active { prev_mid: self.mid };
                self.emit_began_moved(effects, (dx0 * scale, dy0 * scale), emit_wheel);
            }
            PanChannel::Active { prev_mid } => {
                let delta = (self.mid.0 - prev_mid.0, self.mid.1 - prev_mid.1);
                self.pan = PanChannel::Active { prev_mid: self.mid };
                if (delta.0 != 0.0 || delta.1 != 0.0) && finite_point(delta) {
                    self.emit_moved(effects, delta, emit_wheel);
                }
            }
        }
    }

    fn step_pinch(&mut self, raw_span: f32, effects: &mut Effects<TouchEffect>) -> bool {
        if !raw_span.is_finite() { return false; }
        match self.pinch {
            PinchChannel::Disabled => false,
            PinchChannel::Armed { initial_span } => {
                let initial = if initial_span.is_finite() { initial_span } else { raw_span };
                let diff = raw_span - initial;
                if diff.abs() <= SPAN_SLOP {
                    if !initial_span.is_finite() { self.pinch = PinchChannel::Armed { initial_span: initial }; }
                    return false;
                }
                let boundary = (initial + if diff > 0.0 { SPAN_SLOP } else { -SPAN_SLOP }).max(MIN_SPAN);
                let curr = raw_span.max(MIN_SPAN);
                self.pinch = PinchChannel::Active { prev_span: curr };
                self.emit_began_moved(effects, finite_or_zero(curr / boundary - 1.0), emit_magnify);
                true
            }
            PinchChannel::Active { prev_span } => {
                let curr = raw_span.max(MIN_SPAN);
                let delta = finite_or_zero(curr / prev_span - 1.0);
                self.pinch = PinchChannel::Active { prev_span: curr };
                self.emit_moved(effects, delta, emit_magnify);
                false
            }
        }
    }

    fn step_rotate(&mut self, raw_span: f32, effects: &mut Effects<TouchEffect>) {
        if !raw_span.is_finite() || raw_span < MIN_SPAN { return; }
        let angle = finger_angle_deg(self.first.pos, self.second.pos);
        if !angle.is_finite() { return; }
        match self.rotate {
            RotateChannel::Disabled => {}
            RotateChannel::Armed { anchored, prev_angle, cumulative } => {
                if !anchored {
                    self.rotate = RotateChannel::Armed { anchored: true, prev_angle: angle, cumulative: 0.0 };
                    return;
                }
                let next_cum = cumulative + wrap_deg(angle - prev_angle);
                if next_cum.abs() <= ROTATE_SLOP_DEG {
                    self.rotate = RotateChannel::Armed { anchored: true, prev_angle: angle, cumulative: next_cum };
                    return;
                }
                let excess = if next_cum > 0.0 { next_cum - ROTATE_SLOP_DEG } else { next_cum + ROTATE_SLOP_DEG };
                self.rotate = RotateChannel::Active { prev_angle: angle };
                self.emit_began_moved(effects, excess, emit_rotate);
            }
            RotateChannel::Active { prev_angle } => {
                let degrees = wrap_deg(angle - prev_angle);
                self.rotate = RotateChannel::Active { prev_angle: angle };
                if degrees != 0.0 { self.emit_moved(effects, degrees, emit_rotate); }
            }
        }
    }
}

/// Processes a move while two fingers are tracked. Ignores any third or further finger.
/// Emits events strictly in order: two-finger pan (`on_wheel`, `touch: true`), then pinch
/// (`on_magnify`), then rotation (`on_rotate`), so pan followed by zoom keeps both fingers
/// pinned to their world points.
pub(super) fn step_two_finger_move(tf: &mut TwoFinger, id: u64, pos: (f32, f32)) -> Effects<TouchEffect> {
    if id == tf.first.id { tf.first.pos = pos; } else if id == tf.second.id { tf.second.pos = pos; } else { return Effects::none(); }
    let next_mid = midpoint(tf.first.pos, tf.second.pos);
    if finite_point(next_mid) { tf.mid = next_mid; }
    let raw_span = span(tf.first.pos, tf.second.pos);
    let mut effects = Effects::none();
    tf.step_pan(&mut effects);
    let mut pinch_effects = Effects::none();
    if tf.step_pinch(raw_span, &mut pinch_effects) && matches!(tf.pan, PanChannel::Armed) {
        // Matching Chromium `GestureProvider::SendImpl` on `kGesturePinchBegin`: begin pan at
        // the current midpoint with (0, 0) ahead of `Magnify(Began)` so subsequent moves track
        // both fingers 1:1 without waiting another 8 pt.
        tf.pan = PanChannel::Active { prev_mid: tf.mid };
        effects.push(emit_wheel((0.0, 0.0), tf.mid, tf.initial_mid, GesturePhase::Began, false));
    }
    effects.extend(pinch_effects);
    tf.step_rotate(raw_span, &mut effects);
    effects
}

pub(super) fn step_two_finger_end(tf: TwoFinger, id: u64, pos: (f32, f32), cancelled: bool) -> Option<(Contact, Effects<TouchEffect>)> {
    let remaining = if id == tf.first.id { tf.second } else if id == tf.second.id { tf.first } else { return None };
    let mid = if cancelled || !finite_point(pos) { tf.mid } else { midpoint(remaining.pos, pos) };
    let mut effects = Effects::none();
    if matches!(tf.pan, PanChannel::Active { .. }) { effects.push(emit_wheel((0.0, 0.0), mid, mid, GesturePhase::Ended, cancelled)); }
    if matches!(tf.pinch, PinchChannel::Active { .. }) { effects.push(emit_magnify(0.0, mid, mid, GesturePhase::Ended, cancelled)); }
    if matches!(tf.rotate, RotateChannel::Active { .. }) { effects.push(emit_rotate(0.0, mid, mid, GesturePhase::Ended, cancelled)); }
    Some((remaining, effects))
}

/// Keeps the remaining finger's live position current while quiescent after a pinch ends.
pub(super) fn step_post_pinch_move(c: &mut Contact, id: u64, pos: (f32, f32)) -> Effects<TouchEffect> {
    if c.id == id && finite_point(pos) { c.pos = pos; }
    Effects::none()
}

impl super::ExtraContacts {
    #[inline]
    pub(super) fn contains(&self, id: u64) -> bool {
        let len = usize::from(self.len);
        self.ids[..len].contains(&id)
            || self.overflow.as_deref().is_some_and(|v| v.contains(&id))
    }
}

impl super::TouchState {
    #[inline]
    pub(in crate::runtime::input) fn has_contact(&self, id: u64) -> bool {
        match self {
            Self::Idle => false,
            Self::Single(f) => f.id == id || f.extra.contains(id),
            Self::TwoFinger(tf) => tf.first.id == id || tf.second.id == id,
            Self::PostPinch(c) => c.id == id,
            Self::Draining(extra) => extra.contains(id),
        }
    }

    #[inline]
    pub(in crate::runtime::input) fn contact_pos(&self, id: u64) -> Option<(f32, f32)> {
        match self {
            Self::Single(f) if f.id == id => Some(f.pos),
            Self::TwoFinger(tf) if tf.first.id == id => Some(tf.first.pos),
            Self::TwoFinger(tf) if tf.second.id == id => Some(tf.second.pos),
            Self::PostPinch(c) if c.id == id => Some(c.pos),
            Self::Idle
            | Self::Single(_)
            | Self::TwoFinger(_)
            | Self::PostPinch(_)
            | Self::Draining(_) => None,
        }
    }
}
