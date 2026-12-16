//! Pan, pinch and rotate channel transitions for the primary contact pair.

use super::{
    ArenaContact, GestureChannel, PanChan, PinchChan, PinchRotateRecognizer, RecognizerOutput,
    RotateChan,
};
use crate::GesturePhase;
#[inline] fn midpoint(a: (f32, f32), b: (f32, f32)) -> (f32, f32) { ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5) }
#[inline] fn span(a: (f32, f32), b: (f32, f32)) -> f32 { (b.0 - a.0).hypot(b.1 - a.1) }
#[inline] fn finger_angle_deg(a: (f32, f32), b: (f32, f32)) -> f32 { (b.1 - a.1).atan2(b.0 - a.0).to_degrees() }
#[inline] fn wrap_deg(mut deg: f32) -> f32 { while deg > 180.0 { deg -= 360.0; } while deg < -180.0 { deg += 360.0; } deg }

#[inline]
fn pan_out(
    phase: GesturePhase,
    pos: (f32, f32),
    delta: (f32, f32),
    total: (f32, f32),
    time: f64,
    cancelled: bool,
) -> RecognizerOutput {
    RecognizerOutput::Pan {
        phase,
        pos,
        dx: delta.0,
        dy: delta.1,
        total_dx: total.0,
        total_dy: total.1,
        time,
        cancelled,
    }
}

#[inline]
fn pinch_out(
    phase: GesturePhase,
    mid: (f32, f32),
    delta: f32,
    contact_count: usize,
    time: f64,
    cancelled: bool,
) -> RecognizerOutput {
    RecognizerOutput::Pinch { phase, mid, delta, contact_count, time, cancelled }
}

#[inline]
fn rotate_out(
    phase: GesturePhase,
    mid: (f32, f32),
    degrees: f32,
    contact_count: usize,
    time: f64,
    cancelled: bool,
) -> RecognizerOutput {
    RecognizerOutput::Rotate { phase, mid, degrees, contact_count, time, cancelled }
}

impl PinchRotateRecognizer {
    fn can_activate(&self, channel: GestureChannel) -> bool {
        let checks = [
            (GestureChannel::Pan, self.is_channel_active(GestureChannel::Pan)),
            (GestureChannel::Pinch, self.is_channel_active(GestureChannel::Pinch)),
            (GestureChannel::Rotate, self.is_channel_active(GestureChannel::Rotate)),
        ];
        checks.iter().all(|&(active_ch, is_active)| {
            !is_active || self.dominance.allows(active_ch, channel)
        })
    }

    fn apply_lockouts_for(&mut self, activated: GestureChannel) {
        if self.dominant.is_none() {
            self.dominant = Some(activated);
        }
        if !self.dominance.allows(activated, GestureChannel::Pan)
            && matches!(self.pan, PanChan::Armed { .. })
        {
            self.pan = PanChan::LockedOut;
        }
        if !self.dominance.allows(activated, GestureChannel::Pinch)
            && matches!(self.pinch, PinchChan::Armed { .. })
        {
            self.pinch = PinchChan::LockedOut;
        }
        if !self.dominance.allows(activated, GestureChannel::Rotate)
            && matches!(self.rotate, RotateChan::Armed { .. })
        {
            self.rotate = RotateChan::LockedOut;
        }
    }

    #[doc(hidden)] pub fn arm_from_pair(&mut self, a: ArenaContact, b: ArenaContact) {
        let m = midpoint(a.pos, b.pos);
        let s = span(a.pos, b.pos);
        self.pair = Some((a.id, b.id));
        self.mid = if m.0.is_finite() && m.1.is_finite() { m } else { (0.0, 0.0) };
        self.dominant = None;
        self.pan = if self.enable_pan {
            PanChan::Armed { initial_mid: self.mid }
        } else {
            PanChan::Disabled
        };
        self.pinch = if self.enable_pinch {
            PinchChan::Armed { initial_span: s }
        } else {
            PinchChan::Disabled
        };
        self.rotate = if self.enable_rotate {
            if s.is_finite() && s >= self.min_span {
                let ang = finger_angle_deg(a.pos, b.pos);
                RotateChan::Armed {
                    anchored: ang.is_finite(),
                    prev_angle: if ang.is_finite() { ang } else { 0.0 },
                    cumulative: 0.0,
                }
            } else {
                RotateChan::Armed { anchored: false, prev_angle: 0.0, cumulative: 0.0 }
            }
        } else {
            RotateChan::Disabled
        };
    }

    /// Re-anchors the reference pair when one primary finger lifts while at least `min_contacts`
    /// fingers remain down (for example, finger 1 lifts out of 3 active fingers, smoothly handing
    /// off to fingers 2 and 3 without jumping midpoint, span, or angle).
    #[doc(hidden)] pub fn reanchor_pair(&mut self, a: ArenaContact, b: ArenaContact) {
        let m = midpoint(a.pos, b.pos);
        let s = span(a.pos, b.pos);
        self.pair = Some((a.id, b.id));
        if m.0.is_finite() && m.1.is_finite() {
            self.mid = m;
        }
        self.pan = match self.pan {
            PanChan::Armed { .. } => PanChan::Armed { initial_mid: self.mid },
            PanChan::Active { total, .. } => PanChan::Active { prev_mid: self.mid, total },
            other => other,
        };
        self.pinch = match self.pinch {
            PinchChan::Armed { .. } => PinchChan::Armed { initial_span: s },
            PinchChan::Active { .. } => {
                let clamped = if s.is_finite() { s.max(self.min_span) } else { self.min_span };
                PinchChan::Active { prev_span: clamped }
            }
            other => other,
        };
        self.rotate = match self.rotate {
            RotateChan::Armed { cumulative, .. } => {
                if s.is_finite() && s >= self.min_span {
                    let ang = finger_angle_deg(a.pos, b.pos);
                    RotateChan::Armed {
                        anchored: ang.is_finite(),
                        prev_angle: if ang.is_finite() { ang } else { 0.0 },
                        cumulative,
                    }
                } else {
                    RotateChan::Armed { anchored: false, prev_angle: 0.0, cumulative }
                }
            }
            RotateChan::Active { prev_angle } => {
                let next_angle = if s.is_finite() && s >= self.min_span {
                    let ang = finger_angle_deg(a.pos, b.pos);
                    if ang.is_finite() { ang } else { prev_angle }
                } else {
                    prev_angle
                };
                RotateChan::Active { prev_angle: next_angle }
            }
            other => other,
        };
    }

    fn emit_or_buffer(&mut self, item: RecognizerOutput, out: &mut Vec<RecognizerOutput>) {
        if self.arena_won {
            out.push(item);
        } else {
            self.pending_out.push(item);
        }
    }

    #[doc(hidden)] pub fn end_active_channels(
        &mut self,
        time: f64,
        cancelled: bool,
        contact_count: usize,
        out: &mut Vec<RecognizerOutput>,
    ) {
        if let PanChan::Active { total, .. } = self.pan {
            self.emit_or_buffer(pan_out(GesturePhase::Ended, self.mid, (0.0, 0.0), (total.0, total.1), time, cancelled), out);
        }
        if matches!(self.pinch, PinchChan::Active { .. }) {
            self.emit_or_buffer(pinch_out(GesturePhase::Ended, self.mid, 0.0, contact_count, time, cancelled), out);
        }
        if matches!(self.rotate, RotateChan::Active { .. }) {
            self.emit_or_buffer(rotate_out(GesturePhase::Ended, self.mid, 0.0, contact_count, time, cancelled), out);
        }
        self.pair = None;
        self.dominant = None;
        self.pan = PanChan::Disabled;
        self.pinch = PinchChan::Disabled;
        self.rotate = RotateChan::Disabled;
    }

    #[doc(hidden)] pub fn step_channels(
        &mut self,
        a: ArenaContact,
        b: ArenaContact,
        contact_count: usize,
        time: f64,
        out: &mut Vec<RecognizerOutput>,
    ) -> bool {
        let next_mid = midpoint(a.pos, b.pos);
        if next_mid.0.is_finite() && next_mid.1.is_finite() {
            self.mid = next_mid;
        }
        let raw_span = span(a.pos, b.pos);
        let mut newly_activated = false;

        // 1. Pan channel
        match self.pan {
            PanChan::Disabled | PanChan::LockedOut => {}
            PanChan::Armed { initial_mid } => {
                let (dx0, dy0) = (self.mid.0 - initial_mid.0, self.mid.1 - initial_mid.1);
                let d = dx0.hypot(dy0);
                if d.is_finite() && d > self.pan_slop {
                    if self.can_activate(GestureChannel::Pan) {
                        let scale = (d - self.pan_slop) / d;
                        let (dx, dy) = (dx0 * scale, dy0 * scale);
                        self.pan = PanChan::Active { prev_mid: self.mid, total: (dx, dy) };
                        self.apply_lockouts_for(GestureChannel::Pan);
                        newly_activated = true;
                        self.emit_or_buffer(pan_out(GesturePhase::Began, self.mid, (0.0, 0.0), (0.0, 0.0), time, false), out);
                        self.emit_or_buffer(
                            RecognizerOutput::Pan {
                                phase: GesturePhase::Moved,
                                pos: self.mid,
                                dx,
                                dy,
                                total_dx: dx,
                                total_dy: dy,
                                time,
                                cancelled: false,
                            },
                            out,
                        );
                    } else {
                        self.pan = PanChan::LockedOut;
                    }
                }
            }
            PanChan::Active { prev_mid, total } => {
                let (dx, dy) = (self.mid.0 - prev_mid.0, self.mid.1 - prev_mid.1);
                let next_total = (total.0 + dx, total.1 + dy);
                self.pan = PanChan::Active { prev_mid: self.mid, total: next_total };
                if (dx != 0.0 || dy != 0.0) && dx.is_finite() && dy.is_finite() {
                    self.emit_or_buffer(
                        RecognizerOutput::Pan {
                            phase: GesturePhase::Moved,
                            pos: self.mid,
                            dx,
                            dy,
                            total_dx: next_total.0,
                            total_dy: next_total.1,
                            time,
                            cancelled: false,
                        },
                        out,
                    );
                }
            }
        }

        // 2. Pinch channel (optionally force-starts armed pan ahead of Magnify(Began) when allowed)
        if raw_span.is_finite() {
            match self.pinch {
                PinchChan::Disabled | PinchChan::LockedOut => {}
                PinchChan::Armed { initial_span } => {
                    let initial = if initial_span.is_finite() { initial_span } else { raw_span };
                    let diff = raw_span - initial;
                    if diff.abs() > self.span_slop {
                        if self.can_activate(GestureChannel::Pinch) {
                            let boundary = if diff > 0.0 {
                                (initial + self.span_slop).max(self.min_span)
                            } else {
                                (initial - self.span_slop).max(self.min_span)
                            };
                            let curr = raw_span.max(self.min_span);
                            let raw_delta = curr / boundary - 1.0;
                            let delta = if raw_delta.is_finite() { raw_delta } else { 0.0 };
                            if self.force_pan_on_pinch
                                && matches!(self.pan, PanChan::Armed { .. })
                                && self.dominance.allows(GestureChannel::Pinch, GestureChannel::Pan)
                                && self.can_activate(GestureChannel::Pan)
                            {
                                self.pan =
                                    PanChan::Active { prev_mid: self.mid, total: (0.0, 0.0) };
                                self.emit_or_buffer(pan_out(GesturePhase::Began, self.mid, (0.0, 0.0), (0.0, 0.0), time, false), out);
                            }
                            self.pinch = PinchChan::Active { prev_span: curr };
                            self.apply_lockouts_for(GestureChannel::Pinch);
                            newly_activated = true;
                            self.emit_or_buffer(pinch_out(GesturePhase::Began, self.mid, 0.0, contact_count, time, false), out);
                            self.emit_or_buffer(pinch_out(GesturePhase::Moved, self.mid, delta, contact_count, time, false), out);
                        } else {
                            self.pinch = PinchChan::LockedOut;
                        }
                    } else if !initial_span.is_finite() {
                        self.pinch = PinchChan::Armed { initial_span: initial };
                    }
                }
                PinchChan::Active { prev_span } => {
                    let curr = raw_span.max(self.min_span);
                    let raw_delta = curr / prev_span - 1.0;
                    let delta = if raw_delta.is_finite() { raw_delta } else { 0.0 };
                    self.pinch = PinchChan::Active { prev_span: curr };
                    if delta != 0.0 {
                        self.emit_or_buffer(pinch_out(GesturePhase::Moved, self.mid, delta, contact_count, time, false), out);
                    }
                }
            }
        }

        // 3. Rotate channel
        if raw_span.is_finite() && raw_span >= self.min_span {
            let angle = finger_angle_deg(a.pos, b.pos);
            if angle.is_finite() {
                match self.rotate {
                    RotateChan::Disabled | RotateChan::LockedOut => {}
                    RotateChan::Armed { anchored, prev_angle, cumulative } => {
                        if !anchored {
                            self.rotate = RotateChan::Armed {
                                anchored: true,
                                prev_angle: angle,
                                cumulative: 0.0,
                            };
                        } else {
                            let next_cum = cumulative + wrap_deg(angle - prev_angle);
                            if next_cum.abs() > self.rotate_slop_deg {
                                if self.can_activate(GestureChannel::Rotate) {
                                    let excess = if next_cum > 0.0 {
                                        next_cum - self.rotate_slop_deg
                                    } else {
                                        next_cum + self.rotate_slop_deg
                                    };
                                    self.rotate = RotateChan::Active { prev_angle: angle };
                                    self.apply_lockouts_for(GestureChannel::Rotate);
                                    newly_activated = true;
                                    self.emit_or_buffer(rotate_out(GesturePhase::Began, self.mid, 0.0, contact_count, time, false), out);
                                    self.emit_or_buffer(rotate_out(GesturePhase::Moved, self.mid, excess, contact_count, time, false), out);
                                } else {
                                    self.rotate = RotateChan::LockedOut;
                                }
                            } else {
                                self.rotate = RotateChan::Armed {
                                    anchored: true,
                                    prev_angle: angle,
                                    cumulative: next_cum,
                                };
                            }
                        }
                    }
                    RotateChan::Active { prev_angle } => {
                        let degrees = wrap_deg(angle - prev_angle);
                        self.rotate = RotateChan::Active { prev_angle: angle };
                        if degrees != 0.0 {
                            self.emit_or_buffer(rotate_out(GesturePhase::Moved, self.mid, degrees, contact_count, time, false), out);
                        }
                    }
                }
            }
        }

        newly_activated
    }
}
