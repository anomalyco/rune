//! Long-press and directional/free-axis pan recognizers.

use crate::GesturePhase;

use super::types::{dist, sanitize_non_neg_f32, sanitize_pos_f64};
use super::{
    ArenaDecision, ArenaEvent, ArenaMember, ArenaPointerKind, ArenaResolution, ContactTracker,
    DEFAULT_LONG_PRESS_DELAY, DEFAULT_PAN_SLOP, DEFAULT_TAP_SLOP, RecognizerOutput,
};

/// Axis constraint for [`PanRecognizer`], matching `El::claims_drag_axis` / `touch_drag_axis`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PanAxis {
    /// Activate once Euclidean travel crosses `slop` in any direction.
    #[default]
    Free,
    /// Activate once `|dx| > slop` while `|dx| > |dy|`; reject if `|dy| > slop` first.
    Horizontal,
    /// Activate once `|dy| > slop` while `|dy| > |dx|`; reject if `|dx| > slop` first.
    Vertical,
}

impl PanAxis {
    /// Converts Rune's `horizontal: bool` axis flag into a [`PanAxis`].
    #[inline]
    pub fn from_horizontal(horizontal: bool) -> Self {
        if horizontal {
            Self::Horizontal
        } else {
            Self::Vertical
        }
    }
}

// ---------------------------------------------------------------------------
// LongPressRecognizer
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
enum LongPressPhase {
    Idle,
    Armed {
        contact_id: u64,
        origin: (f32, f32),
        pos: (f32, f32),
        deadline: f64,
    },
    Ready {
        pos: (f32, f32),
        time: f64,
    },
    Done,
}

/// Long-press recognizer driven strictly by virtual-clock deadlines (`delay` default `0.5 s`).
#[derive(Clone, Debug)]
pub struct LongPressRecognizer {
    slop: f32,
    delay: f64,
    priority: i32,
    arena_won: bool,
    phase: LongPressPhase,
}

impl Default for LongPressRecognizer {
    fn default() -> Self {
        Self::new()
    }
}

impl LongPressRecognizer {
    /// Creates a long-press recognizer (`slop: 8.0 pt`, `delay: 0.5 s`).
    pub fn new() -> Self {
        Self {
            slop: DEFAULT_TAP_SLOP,
            delay: DEFAULT_LONG_PRESS_DELAY,
            priority: 0,
            arena_won: false,
            phase: LongPressPhase::Idle,
        }
    }

    /// Sets the travel tolerance (logical points) allowed while holding.
    pub fn with_slop(mut self, slop: f32) -> Self {
        self.slop = sanitize_non_neg_f32(slop, DEFAULT_TAP_SLOP);
        self
    }

    /// Sets the hold duration threshold in seconds.
    pub fn with_delay(mut self, seconds: f64) -> Self {
        self.delay = sanitize_pos_f64(seconds, DEFAULT_LONG_PRESS_DELAY);
        self
    }

    /// Sets the recognizer's arbitration priority.
    pub fn with_priority(mut self, priority: i32) -> Self {
        self.priority = priority;
        self
    }
}

impl ArenaMember for LongPressRecognizer {
    fn name(&self) -> &'static str {
        "long_press"
    }

    fn priority(&self) -> i32 {
        self.priority
    }

    fn next_deadline(&self) -> Option<f64> {
        match self.phase {
            LongPressPhase::Armed { deadline, .. } => Some(deadline),
            _ => None,
        }
    }

    fn on_event(
        &mut self,
        event: &ArenaEvent,
        contacts: &ContactTracker,
        out: &mut Vec<RecognizerOutput>,
    ) -> ArenaDecision {
        match *event {
            ArenaEvent::Tick { now } => {
                if let LongPressPhase::Armed { pos, deadline, .. } = self.phase {
                    if now >= deadline {
                        if self.arena_won {
                            self.phase = LongPressPhase::Done;
                            out.push(RecognizerOutput::LongPress { pos, time: now });
                            return ArenaDecision::Pending;
                        }
                        self.phase = LongPressPhase::Ready { pos, time: now };
                        return ArenaDecision::Accept;
                    }
                }
                ArenaDecision::Pending
            }
            ArenaEvent::Blur { .. } => {
                self.phase = LongPressPhase::Done;
                ArenaDecision::Reject
            }
            ArenaEvent::Pointer(ev) => match self.phase {
                LongPressPhase::Idle => {
                    if ev.kind == ArenaPointerKind::Down {
                        if contacts.len() > 1 {
                            self.phase = LongPressPhase::Done;
                            return ArenaDecision::Reject;
                        }
                        self.phase = LongPressPhase::Armed {
                            contact_id: ev.contact_id,
                            origin: ev.pos,
                            pos: ev.pos,
                            deadline: ev.time + self.delay,
                        };
                    }
                    ArenaDecision::Pending
                }
                LongPressPhase::Armed {
                    contact_id,
                    origin,
                    deadline,
                    ..
                } => {
                    if contacts.len() > 1 {
                        self.phase = LongPressPhase::Done;
                        return ArenaDecision::Reject;
                    }
                    if ev.contact_id != contact_id {
                        return ArenaDecision::Pending;
                    }
                    match ev.kind {
                        ArenaPointerKind::Move => {
                            let d = dist(origin, ev.pos);
                            if !d.is_finite() || d > self.slop {
                                self.phase = LongPressPhase::Done;
                                return ArenaDecision::Reject;
                            }
                            if ev.time >= deadline {
                                if self.arena_won {
                                    self.phase = LongPressPhase::Done;
                                    out.push(RecognizerOutput::LongPress {
                                        pos: ev.pos,
                                        time: ev.time,
                                    });
                                    return ArenaDecision::Pending;
                                }
                                self.phase = LongPressPhase::Ready {
                                    pos: ev.pos,
                                    time: ev.time,
                                };
                                return ArenaDecision::Accept;
                            }
                            self.phase = LongPressPhase::Armed {
                                contact_id,
                                origin,
                                pos: ev.pos,
                                deadline,
                            };
                            ArenaDecision::Pending
                        }
                        ArenaPointerKind::Up | ArenaPointerKind::Cancel => {
                            self.phase = LongPressPhase::Done;
                            ArenaDecision::Reject
                        }
                        ArenaPointerKind::Down => ArenaDecision::Pending,
                    }
                }
                LongPressPhase::Ready { .. } | LongPressPhase::Done => ArenaDecision::Pending,
            },
        }
    }

    fn on_resolve(&mut self, resolution: ArenaResolution, out: &mut Vec<RecognizerOutput>) {
        match resolution {
            ArenaResolution::Accepted => {
                self.arena_won = true;
                if let LongPressPhase::Ready { pos, time } = self.phase {
                    self.phase = LongPressPhase::Done;
                    out.push(RecognizerOutput::LongPress { pos, time });
                }
            }
            ArenaResolution::Rejected | ArenaResolution::Cancelled => {
                self.phase = LongPressPhase::Done;
            }
        }
    }

    fn reset(&mut self) {
        self.arena_won = false;
        self.phase = LongPressPhase::Idle;
    }
}

// ---------------------------------------------------------------------------
// PanRecognizer
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
enum PanPhase {
    Idle,
    Armed {
        contact_id: u64,
        origin: (f32, f32),
    },
    Active {
        contact_id: u64,
        prev: (f32, f32),
        total: (f32, f32),
        last_time: f64,
    },
    Done,
}

/// Directional or free-form pan/drag recognizer with slop subtraction on activation.
#[derive(Clone, Debug)]
pub struct PanRecognizer {
    slop: f32,
    axis: PanAxis,
    max_contacts: Option<std::num::NonZeroU32>,
    priority: i32,
    arena_won: bool,
    phase: PanPhase,
    pending_out: Vec<RecognizerOutput>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<PanRecognizer>() == 80);

impl Default for PanRecognizer {
    fn default() -> Self {
        Self::new()
    }
}

impl PanRecognizer {
    /// Creates a free-axis pan recognizer (`slop: 8.0 pt`, `axis: PanAxis::Free`).
    pub fn new() -> Self {
        Self {
            slop: DEFAULT_PAN_SLOP,
            axis: PanAxis::Free,
            max_contacts: None,
            priority: 0,
            arena_won: false,
            phase: PanPhase::Idle,
            pending_out: Vec::new(),
        }
    }

    /// Creates a horizontal-locked pan recognizer.
    pub fn horizontal() -> Self {
        Self::new().with_axis(PanAxis::Horizontal)
    }

    /// Creates a vertical-locked pan recognizer.
    pub fn vertical() -> Self {
        Self::new().with_axis(PanAxis::Vertical)
    }

    /// Sets the activation slop in logical points (subtracted from the first `Moved` delta).
    pub fn with_slop(mut self, slop: f32) -> Self {
        self.slop = sanitize_non_neg_f32(slop, DEFAULT_PAN_SLOP);
        self
    }

    /// Sets the directional axis constraint.
    pub fn with_axis(mut self, axis: PanAxis) -> Self {
        self.axis = axis;
        self
    }

    /// Optionally rejects while armed if simultaneous contacts exceed `max` (e.g. `Some(1)` to
    /// yield single-finger pan automatically when a second finger lands).
    pub fn with_max_contacts(mut self, max: Option<usize>) -> Self {
        self.max_contacts = max.map(|m| {
            std::num::NonZeroU32::new(m.clamp(1, u32::MAX as usize) as u32)
                .expect("clamped max_contacts >= 1")
        });
        self
    }

    /// Sets the recognizer's arbitration priority.
    pub fn with_priority(mut self, priority: i32) -> Self {
        self.priority = priority;
        self
    }

    fn emit_or_buffer(&mut self, item: RecognizerOutput, out: &mut Vec<RecognizerOutput>) {
        if self.arena_won {
            out.push(item);
        } else {
            self.pending_out.push(item);
        }
    }

    fn activation_delta(&self, dx0: f32, dy0: f32) -> Option<Result<(f32, f32), ()>> {
        if !dx0.is_finite() || !dy0.is_finite() {
            return None;
        }
        match self.axis {
            PanAxis::Free => {
                let d = dx0.hypot(dy0);
                if !d.is_finite() || d <= self.slop {
                    return None;
                }
                let scale = if d > 0.0 { (d - self.slop) / d } else { 0.0 };
                Some(Ok((dx0 * scale, dy0 * scale)))
            }
            PanAxis::Horizontal => {
                let (ax, ay) = (dx0.abs(), dy0.abs());
                if ax > self.slop && ax > ay {
                    let excess = if dx0 > 0.0 {
                        dx0 - self.slop
                    } else {
                        dx0 + self.slop
                    };
                    Some(Ok((excess, dy0)))
                } else if ay > self.slop {
                    Some(Err(()))
                } else {
                    None
                }
            }
            PanAxis::Vertical => {
                let (ax, ay) = (dx0.abs(), dy0.abs());
                if ay > self.slop && ay > ax {
                    let excess = if dy0 > 0.0 {
                        dy0 - self.slop
                    } else {
                        dy0 + self.slop
                    };
                    Some(Ok((dx0, excess)))
                } else if ax > self.slop {
                    Some(Err(()))
                } else {
                    None
                }
            }
        }
    }
}

impl ArenaMember for PanRecognizer {
    fn name(&self) -> &'static str {
        "pan"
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
        match self.phase {
            PanPhase::Idle => {
                if ev.kind == ArenaPointerKind::Down {
                    if self
                        .max_contacts
                        .is_some_and(|m| contacts.len() > m.get() as usize)
                    {
                        self.phase = PanPhase::Done;
                        return ArenaDecision::Reject;
                    }
                    self.phase = PanPhase::Armed {
                        contact_id: ev.contact_id,
                        origin: ev.pos,
                    };
                }
                ArenaDecision::Pending
            }
            PanPhase::Armed { contact_id, origin } => {
                if self
                    .max_contacts
                    .is_some_and(|m| contacts.len() > m.get() as usize)
                {
                    self.phase = PanPhase::Done;
                    return ArenaDecision::Reject;
                }
                if ev.contact_id != contact_id {
                    return ArenaDecision::Pending;
                }
                match ev.kind {
                    ArenaPointerKind::Move => {
                        let (dx0, dy0) = (ev.pos.0 - origin.0, ev.pos.1 - origin.1);
                        match self.activation_delta(dx0, dy0) {
                            None => ArenaDecision::Pending,
                            Some(Err(())) => {
                                self.phase = PanPhase::Done;
                                ArenaDecision::Reject
                            }
                            Some(Ok((dx, dy))) => {
                                self.phase = PanPhase::Active {
                                    contact_id,
                                    prev: ev.pos,
                                    total: (dx, dy),
                                    last_time: ev.time,
                                };
                                self.emit_or_buffer(
                                    RecognizerOutput::Pan {
                                        phase: GesturePhase::Began,
                                        pos: ev.pos,
                                        dx: 0.0,
                                        dy: 0.0,
                                        total_dx: 0.0,
                                        total_dy: 0.0,
                                        time: ev.time,
                                        cancelled: false,
                                    },
                                    out,
                                );
                                self.emit_or_buffer(
                                    RecognizerOutput::Pan {
                                        phase: GesturePhase::Moved,
                                        pos: ev.pos,
                                        dx,
                                        dy,
                                        total_dx: dx,
                                        total_dy: dy,
                                        time: ev.time,
                                        cancelled: false,
                                    },
                                    out,
                                );
                                if self.arena_won {
                                    ArenaDecision::Pending
                                } else {
                                    ArenaDecision::Accept
                                }
                            }
                        }
                    }
                    ArenaPointerKind::Up | ArenaPointerKind::Cancel => {
                        self.phase = PanPhase::Done;
                        ArenaDecision::Reject
                    }
                    ArenaPointerKind::Down => ArenaDecision::Pending,
                }
            }
            PanPhase::Active {
                contact_id,
                prev,
                total,
                ..
            } => {
                if ev.contact_id != contact_id {
                    return ArenaDecision::Pending;
                }
                match ev.kind {
                    ArenaPointerKind::Move => {
                        let (dx, dy) = (ev.pos.0 - prev.0, ev.pos.1 - prev.1);
                        let next_total = (total.0 + dx, total.1 + dy);
                        self.phase = PanPhase::Active {
                            contact_id,
                            prev: ev.pos,
                            total: next_total,
                            last_time: ev.time,
                        };
                        if (dx != 0.0 || dy != 0.0) && dx.is_finite() && dy.is_finite() {
                            self.emit_or_buffer(
                                RecognizerOutput::Pan {
                                    phase: GesturePhase::Moved,
                                    pos: ev.pos,
                                    dx,
                                    dy,
                                    total_dx: next_total.0,
                                    total_dy: next_total.1,
                                    time: ev.time,
                                    cancelled: false,
                                },
                                out,
                            );
                        }
                        ArenaDecision::Pending
                    }
                    ArenaPointerKind::Up | ArenaPointerKind::Cancel => {
                        let cancelled = ev.kind == ArenaPointerKind::Cancel;
                        self.phase = PanPhase::Done;
                        self.emit_or_buffer(
                            RecognizerOutput::Pan {
                                phase: GesturePhase::Ended,
                                pos: ev.pos,
                                dx: 0.0,
                                dy: 0.0,
                                total_dx: total.0,
                                total_dy: total.1,
                                time: ev.time,
                                cancelled,
                            },
                            out,
                        );
                        ArenaDecision::Pending
                    }
                    ArenaPointerKind::Down => ArenaDecision::Pending,
                }
            }
            PanPhase::Done => ArenaDecision::Pending,
        }
    }

    fn on_resolve(&mut self, resolution: ArenaResolution, out: &mut Vec<RecognizerOutput>) {
        match resolution {
            ArenaResolution::Accepted => {
                self.arena_won = true;
                out.append(&mut self.pending_out);
            }
            ArenaResolution::Rejected => {
                self.pending_out.clear();
                self.phase = PanPhase::Done;
            }
            ArenaResolution::Cancelled => {
                self.pending_out.clear();
                if self.arena_won {
                    if let PanPhase::Active {
                        prev,
                        total,
                        last_time,
                        ..
                    } = self.phase
                    {
                        out.push(RecognizerOutput::Pan {
                            phase: GesturePhase::Ended,
                            pos: prev,
                            dx: 0.0,
                            dy: 0.0,
                            total_dx: total.0,
                            total_dy: total.1,
                            time: last_time,
                            cancelled: true,
                        });
                    }
                }
                self.phase = PanPhase::Done;
            }
        }
    }

    fn reset(&mut self) {
        self.arena_won = false;
        self.phase = PanPhase::Idle;
        self.pending_out.clear();
    }
}
