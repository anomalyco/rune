//! Multi-touch pan / pinch / rotate recognizer with configurable dominance arbitration and
//! unrestricted (`> 2`) simultaneous contact tracking.

use crate::GesturePhase;

use super::super::touch_machine::{finger_angle_deg, midpoint, span, wrap_deg};
use super::types::sanitize_non_neg_f32;
use super::{
    ArenaContact, ArenaDecision, ArenaEvent, ArenaMember, ArenaPointerKind, ArenaResolution,
    ContactTracker, DEFAULT_MIN_SPAN, DEFAULT_PAN_SLOP, DEFAULT_ROTATE_SLOP_DEG,
    DEFAULT_SPAN_SLOP, RecognizerOutput,
};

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

/// Channel participating in multi-touch arbitration inside [`PinchRotateRecognizer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GestureChannel {
    /// Two-or-more-finger midpoint translation.
    Pan,
    /// Two-finger span magnification / shrink.
    Pinch,
    /// Two-finger angular rotation.
    Rotate,
}

/// Dominance arbitration policy between [`GestureChannel::Pan`], [`GestureChannel::Pinch`], and
/// [`GestureChannel::Rotate`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GestureDominance {
    /// All enabled channels may activate and stream concurrently (Rune's default, preserving
    /// world-point pinning in zoomable canvases and `image_zoom`).
    #[default]
    Simultaneous,
    /// The first channel to cross its activation slop locks out the remaining two until the
    /// multi-touch gesture ends.
    DominantLock,
    /// Pinch and rotate are mutually exclusive (first to activate locks out the other), while pan
    /// remains allowed concurrently with whichever wins.
    PinchRotateExclusive,
    /// Explicit symmetric pairwise allow flags.
    Custom {
        /// Whether pan and pinch may run simultaneously.
        pan_pinch: bool,
        /// Whether pan and rotate may run simultaneously.
        pan_rotate: bool,
        /// Whether pinch and rotate may run simultaneously.
        pinch_rotate: bool,
    },
}

impl GestureDominance {
    /// Returns `true` if channels `a` and `b` are allowed to be active at the same time.
    #[inline]
    pub fn allows(self, a: GestureChannel, b: GestureChannel) -> bool {
        if a == b {
            return true;
        }
        match self {
            Self::Simultaneous => true,
            Self::DominantLock => false,
            Self::PinchRotateExclusive => !matches!(
                (a, b),
                (GestureChannel::Pinch, GestureChannel::Rotate)
                    | (GestureChannel::Rotate, GestureChannel::Pinch)
            ),
            Self::Custom { pan_pinch, pan_rotate, pinch_rotate } => match (a, b) {
                (GestureChannel::Pan, GestureChannel::Pinch)
                | (GestureChannel::Pinch, GestureChannel::Pan) => pan_pinch,
                (GestureChannel::Pan, GestureChannel::Rotate)
                | (GestureChannel::Rotate, GestureChannel::Pan) => pan_rotate,
                (GestureChannel::Pinch, GestureChannel::Rotate)
                | (GestureChannel::Rotate, GestureChannel::Pinch) => pinch_rotate,
                _ => true,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum PanChan {
    Disabled,
    LockedOut,
    Armed { initial_mid: (f32, f32) },
    Active { prev_mid: (f32, f32), total: (f32, f32) },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum PinchChan {
    Disabled,
    LockedOut,
    Armed { initial_span: f32 },
    Active { prev_span: f32 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum RotateChan {
    Disabled,
    LockedOut,
    Armed { anchored: bool, prev_angle: f32, cumulative: f32 },
    Active { prev_angle: f32 },
}

/// Composable multi-touch pan / pinch / rotate recognizer supporting `>= 2` simultaneous contacts
/// without dropping 3rd, 4th, or Nth fingers.
///
/// When more than two fingers are down, every active contact remains tracked in
/// [`Self::tracked_contacts`]; pan/pinch/rotate measure the active primary pair and smoothly
/// re-anchor without jumps if one of the pair lifts while a 3rd+ finger remains down.
///
/// Can be used either as a single combined recognizer with [`GestureDominance`], or split into
/// independent [`Self::two_finger_pan_only`], [`Self::pinch_only`], and [`Self::rotate_only`]
/// arena members composed with [`super::GestureArena::allow_simultaneous`].
#[derive(Clone, Debug)]
pub struct PinchRotateRecognizer {
    enable_pan: bool,
    enable_pinch: bool,
    enable_rotate: bool,
    dominance: GestureDominance,
    force_pan_on_pinch: bool,
    pan_slop: f32,
    span_slop: f32,
    min_span: f32,
    rotate_slop_deg: f32,
    min_contacts: usize,
    priority: i32,

    arena_won: bool,
    pair: Option<(u64, u64)>,
    mid: (f32, f32),
    last_time: f64,
    dominant: Option<GestureChannel>,
    pan: PanChan,
    pinch: PinchChan,
    rotate: RotateChan,
    tracked: Vec<ArenaContact>,
    pending_out: Vec<RecognizerOutput>,
}

impl Default for PinchRotateRecognizer {
    fn default() -> Self {
        Self::new()
    }
}

impl PinchRotateRecognizer {
    /// Creates a combined pan + pinch + rotate recognizer matching Rune's default thresholds and
    /// [`GestureDominance::Simultaneous`] (`force_pan_on_pinch: true`, `min_contacts: 2`).
    pub fn new() -> Self {
        Self {
            enable_pan: true,
            enable_pinch: true,
            enable_rotate: true,
            dominance: GestureDominance::Simultaneous,
            force_pan_on_pinch: true,
            pan_slop: DEFAULT_PAN_SLOP,
            span_slop: DEFAULT_SPAN_SLOP,
            min_span: DEFAULT_MIN_SPAN,
            rotate_slop_deg: DEFAULT_ROTATE_SLOP_DEG,
            min_contacts: 2,
            priority: 0,
            arena_won: false,
            pair: None,
            mid: (0.0, 0.0),
            last_time: 0.0,
            dominant: None,
            pan: PanChan::Disabled,
            pinch: PinchChan::Disabled,
            rotate: RotateChan::Disabled,
            tracked: Vec::new(),
            pending_out: Vec::new(),
        }
    }

    /// Creates a pinch-only recognizer for separate arena composition.
    pub fn pinch_only() -> Self {
        Self::new()
            .with_pan(false)
            .with_pinch(true)
            .with_rotate(false)
            .with_force_pan_on_pinch(false)
    }

    /// Creates a rotate-only recognizer for separate arena composition.
    pub fn rotate_only() -> Self {
        Self::new()
            .with_pan(false)
            .with_pinch(false)
            .with_rotate(true)
            .with_force_pan_on_pinch(false)
    }

    /// Creates a two-finger pan-only recognizer for separate arena composition.
    pub fn two_finger_pan_only() -> Self {
        Self::new()
            .with_pan(true)
            .with_pinch(false)
            .with_rotate(false)
            .with_force_pan_on_pinch(false)
    }

    /// Enables or disables the multi-touch pan channel.
    pub fn with_pan(mut self, enabled: bool) -> Self {
        self.enable_pan = enabled;
        self
    }

    /// Enables or disables the pinch channel.
    pub fn with_pinch(mut self, enabled: bool) -> Self {
        self.enable_pinch = enabled;
        self
    }

    /// Enables or disables the rotate channel.
    pub fn with_rotate(mut self, enabled: bool) -> Self {
        self.enable_rotate = enabled;
        self
    }

    /// Sets the channel dominance arbitration policy.
    pub fn with_dominance(mut self, dominance: GestureDominance) -> Self {
        self.dominance = dominance;
        self
    }

    /// Whether activating pinch immediately begins an armed pan channel (when allowed by
    /// [`GestureDominance`]) to keep both fingers pinned to their world points.
    pub fn with_force_pan_on_pinch(mut self, enabled: bool) -> Self {
        self.force_pan_on_pinch = enabled;
        self
    }

    /// Sets the midpoint pan slop in logical points.
    pub fn with_pan_slop(mut self, slop: f32) -> Self {
        self.pan_slop = sanitize_non_neg_f32(slop, DEFAULT_PAN_SLOP);
        self
    }

    /// Sets the pinch span slop in logical points.
    pub fn with_span_slop(mut self, slop: f32) -> Self {
        self.span_slop = sanitize_non_neg_f32(slop, DEFAULT_SPAN_SLOP);
        self
    }

    /// Sets the minimum span floor in logical points.
    pub fn with_min_span(mut self, min_span: f32) -> Self {
        self.min_span = sanitize_non_neg_f32(min_span, DEFAULT_MIN_SPAN).max(1.0);
        self
    }

    /// Sets the rotation slop in degrees.
    pub fn with_rotate_slop_deg(mut self, degrees: f32) -> Self {
        self.rotate_slop_deg = sanitize_non_neg_f32(degrees, DEFAULT_ROTATE_SLOP_DEG);
        self
    }

    /// Minimum simultaneous contacts required before arming channels (clamped to `>= 2`).
    pub fn with_min_contacts(mut self, min_contacts: usize) -> Self {
        self.min_contacts = min_contacts.max(2);
        self
    }

    /// Sets the recognizer's arbitration priority.
    pub fn with_priority(mut self, priority: i32) -> Self {
        self.priority = priority;
        self
    }

    /// Snapshot of all simultaneous active contacts seen by this recognizer (including 3rd, 4th,
    /// and Nth fingers).
    #[inline]
    pub fn tracked_contacts(&self) -> &[ArenaContact] {
        &self.tracked
    }

    /// Number of currently tracked simultaneous contacts.
    #[inline]
    pub fn contact_count(&self) -> usize {
        self.tracked.len()
    }

    /// First channel that activated in the current multi-touch gesture, if any.
    #[inline]
    pub fn dominant_channel(&self) -> Option<GestureChannel> {
        self.dominant
    }

    /// Whether `channel` is currently active (`Began` emitted and not yet `Ended`).
    #[inline]
    pub fn is_channel_active(&self, channel: GestureChannel) -> bool {
        match channel {
            GestureChannel::Pan => matches!(self.pan, PanChan::Active { .. }),
            GestureChannel::Pinch => matches!(self.pinch, PinchChan::Active { .. }),
            GestureChannel::Rotate => matches!(self.rotate, RotateChan::Active { .. }),
        }
    }

    fn any_channel_active(&self) -> bool {
        self.is_channel_active(GestureChannel::Pan)
            || self.is_channel_active(GestureChannel::Pinch)
            || self.is_channel_active(GestureChannel::Rotate)
    }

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

    fn arm_from_pair(&mut self, a: ArenaContact, b: ArenaContact) {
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
    fn reanchor_pair(&mut self, a: ArenaContact, b: ArenaContact) {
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

    fn end_active_channels(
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

    fn step_channels(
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

impl ArenaMember for PinchRotateRecognizer {
    fn name(&self) -> &'static str {
        "pinch_rotate"
    }

    fn priority(&self) -> i32 {
        self.priority
    }

    fn on_event(
        &mut self,
        event: &ArenaEvent,
        contacts: &ContactTracker,
        out: &mut Vec<RecognizerOutput>,
    ) -> ArenaDecision {
        let ArenaEvent::Pointer(ev) = *event else {
            return ArenaDecision::Pending;
        };
        self.last_time = ev.time;
        self.tracked.clear();
        self.tracked.extend_from_slice(contacts.contacts());

        match ev.kind {
            ArenaPointerKind::Down => {
                if self.pair.is_none() && contacts.len() >= self.min_contacts {
                    if let Some((a, b)) = contacts.primary_pair() {
                        self.arm_from_pair(a, b);
                    }
                }
                ArenaDecision::Pending
            }
            ArenaPointerKind::Move => {
                let Some((id_a, id_b)) = self.pair else {
                    return ArenaDecision::Pending;
                };
                if ev.contact_id != id_a && ev.contact_id != id_b {
                    // 3rd/4th/Nth contact updated in `self.tracked`; primary pair unchanged.
                    return ArenaDecision::Pending;
                }
                let (Some(a), Some(b)) = (contacts.get(id_a).copied(), contacts.get(id_b).copied())
                else {
                    return ArenaDecision::Pending;
                };
                let was_active = self.any_channel_active();
                let activated = self.step_channels(a, b, contacts.len(), ev.time, out);
                if activated && !was_active && !self.arena_won {
                    ArenaDecision::Accept
                } else {
                    ArenaDecision::Pending
                }
            }
            ArenaPointerKind::Up | ArenaPointerKind::Cancel => {
                let cancelled = ev.kind == ArenaPointerKind::Cancel;
                if let Some((id_a, id_b)) = self.pair {
                    if contacts.len() < self.min_contacts {
                        self.end_active_channels(ev.time, cancelled, contacts.len(), out);
                    } else if ev.contact_id == id_a || ev.contact_id == id_b {
                        // Promote next surviving finger (e.g. 3rd/4th contact) without jumping.
                        if let Some((a, b)) = contacts.primary_pair() {
                            self.reanchor_pair(a, b);
                        }
                    }
                }
                if contacts.is_empty() && !self.arena_won && !self.any_channel_active() {
                    return ArenaDecision::Reject;
                }
                ArenaDecision::Pending
            }
        }
    }

    fn on_resolve(&mut self, resolution: ArenaResolution, out: &mut Vec<RecognizerOutput>) {
        match resolution {
            ArenaResolution::Accepted => {
                self.arena_won = true;
                out.extend(self.pending_out.drain(..));
            }
            ArenaResolution::Rejected => {
                self.pending_out.clear();
                self.pair = None;
                self.dominant = None;
                self.pan = PanChan::Disabled;
                self.pinch = PinchChan::Disabled;
                self.rotate = RotateChan::Disabled;
            }
            ArenaResolution::Cancelled => {
                self.pending_out.clear();
                let last_time = self.last_time;
                if self.arena_won {
                    self.end_active_channels(last_time, true, 0, out);
                } else {
                    self.pair = None;
                    self.dominant = None;
                    self.pan = PanChan::Disabled;
                    self.pinch = PinchChan::Disabled;
                    self.rotate = RotateChan::Disabled;
                }
                self.tracked.clear();
            }
        }
    }

    fn reset(&mut self) {
        self.arena_won = false;
        self.pair = None;
        self.mid = (0.0, 0.0);
        self.last_time = 0.0;
        self.dominant = None;
        self.pan = PanChan::Disabled;
        self.pinch = PinchChan::Disabled;
        self.rotate = RotateChan::Disabled;
        self.tracked.clear();
        self.pending_out.clear();
    }
}
