//! Single-tap and exclusive double-tap recognizers plus [`RecognizerOutput`].

use crate::GesturePhase;

use super::types::{dist, sanitize_non_neg_f32, sanitize_pos_f64};
use super::{
    ArenaDecision, ArenaEvent, ArenaMember, ArenaPointerKind, ArenaResolution, ContactTracker,
    DEFAULT_DOUBLE_TAP_INTERVAL, DEFAULT_MULTI_TAP_SLOP, DEFAULT_TAP_SLOP,
};

/// Semantic gesture output emitted by the built-in arena recognizers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RecognizerOutput {
    /// Committed single tap.
    Tap {
        /// Release position in logical points.
        pos: (f32, f32),
        /// Virtual-clock timestamp (seconds) of the tap release.
        time: f64,
    },
    /// Committed double tap.
    DoubleTap {
        /// Second-tap position in logical points.
        pos: (f32, f32),
        /// Virtual-clock timestamp (seconds) when the double tap committed.
        time: f64,
    },
    /// Committed long press after staying within slop until the hold deadline.
    LongPress {
        /// Contact position in logical points when the hold fired.
        pos: (f32, f32),
        /// Virtual-clock timestamp (seconds) when the hold fired.
        time: f64,
    },
    /// Phased pan / drag update (slop subtracted on activation so the first move does not jump).
    Pan {
        /// Lifecycle phase (`Began`, `Moved`, or `Ended`).
        phase: GesturePhase,
        /// Current position (or multi-touch midpoint) in logical points.
        pos: (f32, f32),
        /// Incremental X delta in logical points.
        dx: f32,
        /// Incremental Y delta in logical points.
        dy: f32,
        /// Cumulative X delta since activation in logical points.
        total_dx: f32,
        /// Cumulative Y delta since activation in logical points.
        total_dy: f32,
        /// Virtual-clock timestamp (seconds).
        time: f64,
        /// `true` when ended by pointer cancel, window blur, or arena cancel.
        cancelled: bool,
    },
    /// Phased multi-touch pinch scale update (`>= 2` contacts, `> 2` tracked without dropping).
    Pinch {
        /// Lifecycle phase (`Began`, `Moved`, or `Ended`).
        phase: GesturePhase,
        /// Reference midpoint in logical points.
        mid: (f32, f32),
        /// Fractional scale delta matching `MagnifyEvent::delta` (`curr / prev - 1.0`).
        delta: f32,
        /// Total simultaneous contacts active when this event was emitted.
        contact_count: usize,
        /// Virtual-clock timestamp (seconds).
        time: f64,
        /// `true` when ended by pointer cancel, window blur, or arena cancel.
        cancelled: bool,
    },
    /// Phased multi-touch rotation update (`>= 2` contacts, `> 2` tracked without dropping).
    Rotate {
        /// Lifecycle phase (`Began`, `Moved`, or `Ended`).
        phase: GesturePhase,
        /// Reference midpoint in logical points.
        mid: (f32, f32),
        /// Incremental angular delta in degrees (CCW positive in screen coordinates).
        degrees: f32,
        /// Total simultaneous contacts active when this event was emitted.
        contact_count: usize,
        /// Virtual-clock timestamp (seconds).
        time: f64,
        /// `true` when ended by pointer cancel, window blur, or arena cancel.
        cancelled: bool,
    },
}

/// Whether `pos` strayed more than `slop` from `origin` (or the distance is not finite).
fn out_of_slop(origin: (f32, f32), pos: (f32, f32), slop: f32) -> bool {
    let d = dist(origin, pos);
    !d.is_finite() || d > slop
}

// ---------------------------------------------------------------------------
// TapRecognizer
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
enum TapPhase {
    Idle,
    Armed {
        contact_id: u64,
        origin: (f32, f32),
        down_time: f64,
    },
    WaitingForArena {
        pos: (f32, f32),
        time: f64,
    },
    Done,
}

/// Single-tap recognizer supporting both Rune's default immediate tap-on-release and opt-in
/// exclusive arena hold (waiting for a competing [`DoubleTapRecognizer`] to time out before
/// emitting [`RecognizerOutput::Tap`]).
#[derive(Clone, Debug)]
pub struct TapRecognizer {
    slop: f32,
    /// Positive finite maximum press duration in seconds, or `0.0` when unconstrained.
    max_duration: f64,
    priority: i32,
    flags: u8,
    phase: TapPhase,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<TapRecognizer>() == 56);

impl Default for TapRecognizer {
    fn default() -> Self {
        Self::new()
    }
}

impl TapRecognizer {
    const FLAG_EXCLUSIVE_HOLD: u8 = 1 << 0;
    const FLAG_ARENA_WON: u8 = 1 << 1;

    #[inline]
    const fn exclusive_hold(&self) -> bool {
        (self.flags & Self::FLAG_EXCLUSIVE_HOLD) != 0
    }

    #[inline]
    const fn arena_won(&self) -> bool {
        (self.flags & Self::FLAG_ARENA_WON) != 0
    }

    #[inline]
    fn set_flag(&mut self, bit: u8, on: bool) {
        if on {
            self.flags |= bit;
        } else {
            self.flags &= !bit;
        }
    }

    /// Ends this recognizer's participation in the current gesture.
    fn reject(&mut self) -> ArenaDecision {
        self.phase = TapPhase::Done;
        ArenaDecision::Reject
    }

    /// Creates an immediate single-tap recognizer (`exclusive_hold: false`, `slop: 8.0 pt`),
    /// preserving Rune's default immediate `on_press` behavior.
    pub fn new() -> Self {
        Self {
            slop: DEFAULT_TAP_SLOP,
            max_duration: 0.0,
            priority: 0,
            flags: 0,
            phase: TapPhase::Idle,
        }
    }

    /// Creates an opt-in exclusive single-tap recognizer (`exclusive_hold: true`).
    /// On pointer-up within slop it stays `Pending` until the arena grants victory (for example,
    /// once a competing [`DoubleTapRecognizer`] rejects after its timeout). When no competing
    /// recognizer holds the arena open, it still resolves immediately on release via sweep.
    pub fn exclusive() -> Self {
        Self::new().with_exclusive_hold(true)
    }

    /// Sets the maximum travel distance (logical points) allowed for a tap.
    pub fn with_slop(mut self, slop: f32) -> Self {
        self.slop = sanitize_non_neg_f32(slop, DEFAULT_TAP_SLOP);
        self
    }

    /// Sets an optional maximum press duration in seconds.
    pub fn with_max_duration(mut self, seconds: Option<f64>) -> Self {
        self.max_duration = seconds.filter(|s| s.is_finite() && *s > 0.0).unwrap_or(0.0);
        self
    }

    /// Enables or disables holding tap emission until arena acceptance.
    pub fn with_exclusive_hold(mut self, exclusive: bool) -> Self {
        self.set_flag(Self::FLAG_EXCLUSIVE_HOLD, exclusive);
        self
    }

    /// Sets the recognizer's arbitration priority.
    pub fn with_priority(mut self, priority: i32) -> Self {
        self.priority = priority;
        self
    }
}

impl ArenaMember for TapRecognizer {
    fn name(&self) -> &'static str {
        "tap"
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
            TapPhase::Idle => {
                if ev.kind == ArenaPointerKind::Down {
                    if contacts.len() > 1 {
                        return self.reject();
                    }
                    self.phase = TapPhase::Armed {
                        contact_id: ev.contact_id,
                        origin: ev.pos,
                        down_time: ev.time,
                    };
                }
                ArenaDecision::Pending
            }
            TapPhase::Armed {
                contact_id,
                origin,
                down_time,
            } => {
                if contacts.len() > 1 {
                    return self.reject();
                }
                if ev.contact_id != contact_id {
                    return ArenaDecision::Pending;
                }
                let too_slow = self.max_duration > 0.0 && (ev.time - down_time) > self.max_duration;
                match ev.kind {
                    ArenaPointerKind::Move | ArenaPointerKind::Up
                        if out_of_slop(origin, ev.pos, self.slop) =>
                    {
                        self.reject()
                    }
                    ArenaPointerKind::Move | ArenaPointerKind::Down => ArenaDecision::Pending,
                    ArenaPointerKind::Up if too_slow => self.reject(),
                    ArenaPointerKind::Up => {
                        self.phase = TapPhase::WaitingForArena {
                            pos: ev.pos,
                            time: ev.time,
                        };
                        if self.arena_won() {
                            // Already accepted by the arena: emit the tap right away.
                            self.on_resolve(ArenaResolution::Accepted, out);
                            ArenaDecision::Pending
                        } else if self.exclusive_hold() {
                            ArenaDecision::Pending
                        } else {
                            ArenaDecision::Accept
                        }
                    }
                    ArenaPointerKind::Cancel => self.reject(),
                }
            }
            TapPhase::WaitingForArena { .. } | TapPhase::Done => ArenaDecision::Pending,
        }
    }

    fn on_resolve(&mut self, resolution: ArenaResolution, out: &mut Vec<RecognizerOutput>) {
        match resolution {
            ArenaResolution::Accepted => {
                self.set_flag(Self::FLAG_ARENA_WON, true);
                if let TapPhase::WaitingForArena { pos, time } = self.phase {
                    self.phase = TapPhase::Done;
                    out.push(RecognizerOutput::Tap { pos, time });
                }
            }
            ArenaResolution::Rejected | ArenaResolution::Cancelled => self.phase = TapPhase::Done,
        }
    }

    fn reset(&mut self) {
        self.set_flag(Self::FLAG_ARENA_WON, false);
        self.phase = TapPhase::Idle;
    }
}

// ---------------------------------------------------------------------------
// DoubleTapRecognizer
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
enum DoubleTapPhase {
    Idle,
    FirstDown {
        contact_id: u64,
        origin: (f32, f32),
        deadline: Option<f64>,
    },
    AwaitingSecondTap {
        first_origin: (f32, f32),
        deadline: f64,
    },
    SecondDown {
        contact_id: u64,
        origin: (f32, f32),
        deadline: Option<f64>,
    },
    Ready {
        pos: (f32, f32),
        time: f64,
    },
    Done,
}

/// Double-tap recognizer that holds the [`super::GestureArena`] open after tap 1 release until
/// either a second tap lands within `interval` and `multi_tap_slop` or the virtual-clock deadline
/// expires (rejecting cleanly so an exclusive [`TapRecognizer`] can win without double-firing).
#[derive(Clone, Debug)]
pub struct DoubleTapRecognizer {
    slop: f32,
    multi_tap_slop: f32,
    interval: f64,
    /// Optional per-tap maximum press duration in seconds:
    /// `None` tracks `self.interval`; `Some(0.0)` is unconstrained; `Some(s)` with `s > 0.0`
    /// enforces an explicit per-tap hold limit.
    max_duration: Option<f64>,
    accept_on_second_down: bool,
    priority: i32,
    arena_won: bool,
    phase: DoubleTapPhase,
}

impl Default for DoubleTapRecognizer {
    fn default() -> Self {
        Self::new()
    }
}

impl DoubleTapRecognizer {
    /// Creates a double-tap recognizer with Rune's standard thresholds
    /// (`slop: 8.0 pt`, `multi_tap_slop: 40.0 pt`, `interval: 0.35 s`).
    pub fn new() -> Self {
        Self {
            slop: DEFAULT_TAP_SLOP,
            multi_tap_slop: DEFAULT_MULTI_TAP_SLOP,
            interval: DEFAULT_DOUBLE_TAP_INTERVAL,
            max_duration: None,
            accept_on_second_down: false,
            priority: 1,
            arena_won: false,
            phase: DoubleTapPhase::Idle,
        }
    }

    /// Sets the per-tap travel slop in logical points.
    pub fn with_slop(mut self, slop: f32) -> Self {
        self.slop = sanitize_non_neg_f32(slop, DEFAULT_TAP_SLOP);
        self
    }

    /// Sets the maximum distance (logical points) allowed between tap 1 and tap 2.
    pub fn with_multi_tap_slop(mut self, slop: f32) -> Self {
        self.multi_tap_slop = sanitize_non_neg_f32(slop, DEFAULT_MULTI_TAP_SLOP);
        self
    }

    /// Sets the maximum interval (seconds) between tap 1 release and tap 2 press.
    pub fn with_interval(mut self, seconds: f64) -> Self {
        self.interval = sanitize_pos_f64(seconds, DEFAULT_DOUBLE_TAP_INTERVAL);
        self
    }

    /// Sets an optional maximum hold duration (seconds) for each tap in the double-tap sequence.
    ///
    /// By default each tap's hold duration is bounded by `interval`. Passing `None` (or a
    /// non-positive / non-finite value) disables the hold-duration limit.
    pub fn with_max_duration(mut self, seconds: Option<f64>) -> Self {
        self.max_duration = Some(seconds.filter(|s| s.is_finite() && *s > 0.0).unwrap_or(0.0));
        self
    }

    /// When `true`, accepts immediately on the second tap's `Down` instead of waiting for `Up`.
    pub fn with_accept_on_second_down(mut self, enabled: bool) -> Self {
        self.accept_on_second_down = enabled;
        self
    }

    /// Sets the recognizer's arbitration priority.
    pub fn with_priority(mut self, priority: i32) -> Self {
        self.priority = priority;
        self
    }

    #[inline]
    fn hold_limit(&self) -> Option<f64> {
        match self.max_duration {
            None => Some(self.interval),
            Some(s) if s > 0.0 => Some(s),
            Some(_) => None,
        }
    }

    fn commit(
        &mut self,
        pos: (f32, f32),
        time: f64,
        out: &mut Vec<RecognizerOutput>,
    ) -> ArenaDecision {
        if self.arena_won {
            self.phase = DoubleTapPhase::Done;
            out.push(RecognizerOutput::DoubleTap { pos, time });
            ArenaDecision::Pending
        } else {
            self.phase = DoubleTapPhase::Ready { pos, time };
            ArenaDecision::Accept
        }
    }

    /// Ends this recognizer's participation in the current gesture.
    fn reject(&mut self) -> ArenaDecision {
        self.phase = DoubleTapPhase::Done;
        ArenaDecision::Reject
    }
}

impl ArenaMember for DoubleTapRecognizer {
    fn name(&self) -> &'static str {
        "double_tap"
    }

    fn priority(&self) -> i32 {
        self.priority
    }

    fn next_deadline(&self) -> Option<f64> {
        match self.phase {
            DoubleTapPhase::FirstDown { deadline, .. }
            | DoubleTapPhase::SecondDown { deadline, .. } => deadline,
            DoubleTapPhase::AwaitingSecondTap { deadline, .. } => Some(deadline),
            _ => None,
        }
    }

    fn wants_hold(&self) -> bool {
        matches!(
            self.phase,
            DoubleTapPhase::FirstDown { .. }
                | DoubleTapPhase::AwaitingSecondTap { .. }
                | DoubleTapPhase::SecondDown { .. }
        )
    }

    fn on_event(
        &mut self,
        event: &ArenaEvent,
        contacts: &ContactTracker,
        out: &mut Vec<RecognizerOutput>,
    ) -> ArenaDecision {
        match *event {
            ArenaEvent::Tick { now } if self.next_deadline().is_some_and(|d| now >= d) => {
                self.reject()
            }
            ArenaEvent::Tick { .. } => ArenaDecision::Pending,
            ArenaEvent::Blur { .. } => self.reject(),
            ArenaEvent::Pointer(ev) => match self.phase {
                DoubleTapPhase::Idle => {
                    if ev.kind == ArenaPointerKind::Down {
                        if contacts.len() > 1 {
                            return self.reject();
                        }
                        self.phase = DoubleTapPhase::FirstDown {
                            contact_id: ev.contact_id,
                            origin: ev.pos,
                            deadline: self.hold_limit().map(|limit| ev.time + limit),
                        };
                    }
                    ArenaDecision::Pending
                }
                DoubleTapPhase::FirstDown { contact_id, origin, deadline }
                | DoubleTapPhase::SecondDown { contact_id, origin, deadline } => {
                    if contacts.len() > 1 {
                        return self.reject();
                    }
                    if ev.contact_id != contact_id {
                        return ArenaDecision::Pending;
                    }
                    let second = matches!(self.phase, DoubleTapPhase::SecondDown { .. });
                    let too_slow = deadline.is_some_and(|d| ev.time >= d);
                    match ev.kind {
                        ArenaPointerKind::Move | ArenaPointerKind::Up
                            if out_of_slop(origin, ev.pos, self.slop) || too_slow =>
                        {
                            self.reject()
                        }
                        ArenaPointerKind::Move | ArenaPointerKind::Down => ArenaDecision::Pending,
                        ArenaPointerKind::Up if second => self.commit(ev.pos, ev.time, out),
                        ArenaPointerKind::Up => {
                            self.phase = DoubleTapPhase::AwaitingSecondTap {
                                first_origin: origin,
                                deadline: ev.time + self.interval,
                            };
                            ArenaDecision::Pending
                        }
                        ArenaPointerKind::Cancel => self.reject(),
                    }
                }
                DoubleTapPhase::AwaitingSecondTap {
                    first_origin,
                    deadline,
                } => {
                    if ev.kind == ArenaPointerKind::Cancel || ev.time >= deadline {
                        return self.reject();
                    }
                    if ev.kind == ArenaPointerKind::Down {
                        if contacts.len() > 1
                            || out_of_slop(first_origin, ev.pos, self.multi_tap_slop)
                        {
                            return self.reject();
                        }
                        if self.accept_on_second_down {
                            return self.commit(ev.pos, ev.time, out);
                        }
                        self.phase = DoubleTapPhase::SecondDown {
                            contact_id: ev.contact_id,
                            origin: ev.pos,
                            deadline: self.hold_limit().map(|limit| ev.time + limit),
                        };
                    }
                    ArenaDecision::Pending
                }
                DoubleTapPhase::Ready { .. } | DoubleTapPhase::Done => ArenaDecision::Pending,
            },
        }
    }

    fn on_resolve(&mut self, resolution: ArenaResolution, out: &mut Vec<RecognizerOutput>) {
        match resolution {
            ArenaResolution::Accepted => {
                self.arena_won = true;
                if let DoubleTapPhase::Ready { pos, time } = self.phase {
                    self.phase = DoubleTapPhase::Done;
                    out.push(RecognizerOutput::DoubleTap { pos, time });
                }
            }
            ArenaResolution::Rejected | ArenaResolution::Cancelled => {
                self.phase = DoubleTapPhase::Done
            }
        }
    }

    fn reset(&mut self) {
        self.arena_won = false;
        self.phase = DoubleTapPhase::Idle;
    }
}
