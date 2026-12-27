//! Wheel and trackpad gesture axis locking, vertical run latching, and notch/precision detection.
use crate::NodeId;
use crate::machine::{Attempt, Seq};

/// Seconds without a delta after which the next one starts a new gesture, where the platform
/// reports no phases (a mouse wheel, most trackpads off macOS).
#[doc(hidden)] pub const WHEEL_IDLE: f64 = 0.1;
/// Seconds without a delta after which a gesture the platform began counts as over, should its
/// end never come (the window lost the pointer or focus mid-gesture).
#[doc(hidden)] pub const PHASED_IDLE: f64 = 1.0;
/// A gesture that begins within this many seconds of one ending is its momentum (AppKit
/// reports momentum as a phase of its own), so it keeps the axis.
#[doc(hidden)] pub const MOMENTUM_GAP: f64 = 0.05;
/// Seconds without a delta while a phased trackpad or OS-momentum gesture stays hot for
/// display-link pacing and hover hold (long enough to bridge slow momentum tails, short enough
/// that fingers resting motionless or a missed `Ended` event release cleanly).
const ACTIVE_GESTURE_IDLE: f64 = 0.2;
/// Deadline comparison slack (matching `Nudge`'s `SLACK`) so a wake landing within sub-microsecond
/// IEEE-754 / `time_scale` round-trip error of `due` releases the phased hover hold instead of
/// scheduling a `dt = 0.0` wake spin.
const PHASED_HOLD_SLACK: f64 = 1e-6;
/// A run of vertical deltas stays with the viewport it began on while each comes within this
/// many seconds of the last and the pointer within this many points of where it began, as
/// Chromium latches a wheel's scroll (`content/browser/renderer_host/input/
/// mouse_wheel_phase_handler.cc`: `kDefaultMouseWheelLatchingTransaction`, `kWheelLatchingSlopRegion`).
#[doc(hidden)] pub const RUN_IDLE: f64 = 0.5;
const RUN_SLOP: f32 = 10.0;

/// The wheel or trackpad gesture in progress, and who has it. Its phase carries when its last
/// delta came and, once the platform ended it, when that was: one fact, in one place.
#[derive(Debug, Default)]
#[doc(hidden)] pub struct WheelLock {
    seq: Seq,
    /// The gesture deltas arriving now belong to: a new one whenever a gesture starts or the
    /// window loses the gesture.
    #[doc(hidden)] pub gesture: Attempt,
    /// Who has the gesture's deltas: the arriving gesture's owner, or the previous gesture's
    /// while deltas of it still wait in the queue for `on_wheel` handlers.
    #[doc(hidden)] pub run: WheelRun,
    #[doc(hidden)] pub phase: WheelPhase,
    /// Modifiers of the unphased gesture in progress: changing modifiers ends the timer-based
    /// wheel sequence, as Chromium's `MouseWheelPhaseHandler::HasDifferentModifiers` does.
    mods: Option<crate::Mods>,
    /// The vertical viewport the current run of deltas scrolls, once one has.
    vertical: Option<VerticalRun>,
    /// Whether the current run of deltas is a notched wheel's.
    kind: DeltaKind,
    /// Remaining `(gesture, count)` runs of `Action::Wheel` / `Action::WheelRepost` still inside
    /// the detached `pending_actions` deque of an active `run_action_queue_active` pass, in FIFO
    /// order. Cleared when that pass exits (including early break or unwind).
    draining_wheels: std::collections::VecDeque<(Attempt, u32)>,
    /// Parked scroll-axis state (`Unpicked` subpixel delta, `Vertical`, or `Horizontal`) for
    /// active gestures whose `WheelOwner::Handler` is retained while forwarding wheel deltas.
    policy_owners: [Option<(Attempt, NodeId, WheelOwner)>; 2],
    /// Scoped `WheelCurve` overrides for active forwarded gestures (`Tx::forward_wheel_with`).
    pub(crate) forward_curves: [Option<(Attempt, crate::WheelCurve)>; 2],
}

/// What a run of wheel deltas is while its deltas keep coming (within `RUN_IDLE`): a notched
/// wheel's whole lines, or a precision touchpad's or a free-spinning wheel's fractions. A run is
/// notched while every delta is whole, and precise from its first fraction to its end: a fast
/// swipe's delta that happens to be a whole line stays precise, rather than starting an ease the
/// next fraction throws away.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum DeltaKind {
    #[default]
    Idle,
    Notched {
        at: f64,
    },
    Precise {
        at: f64,
    },
}

impl DeltaKind {
    /// Read-only preview of [`Self::step`] without mutating the run's delta kind.
    fn preview(self, now: f64, whole: bool, known: bool) -> bool {
        if known { return whole; }
        match self {
            DeltaKind::Notched { at } | DeltaKind::Precise { at } if now - at > RUN_IDLE => whole,
            // A fraction ends a run of whole lines' easing: a touchpad swipe whose first delta was
            // exactly a line is precise from its first fraction on.
            DeltaKind::Notched { .. } => whole,
            DeltaKind::Precise { .. } => false,
            DeltaKind::Idle => whole,
        }
    }

    /// A delta at `now`, whole lines (`whole`) or not: what the run it belongs to is.
    fn step(&mut self, now: f64, whole: bool, known: bool) -> bool {
        let notched = self.preview(now, whole, known);
        *self = if notched {
            DeltaKind::Notched { at: now }
        } else {
            DeltaKind::Precise { at: now }
        };
        notched
    }
}

/// A run of vertical deltas and the viewport it keeps to: cc scrolls only the latched scroller,
/// so one that reaches its end mid-run takes the rest of the run, and the one around it moves
/// from the next run on. `down` is its first delta's direction; `moved`, whether that delta
/// moved the viewport: only a run whose first delta moved nothing ends when the wheel turns
/// (`ShouldBreakLatchingDueToDirectionChange`).
#[derive(Clone, Copy, Debug)]
struct VerticalRun {
    id: NodeId,
    at: f64,
    x: f32,
    y: f32,
    mods: crate::Mods,
    down: bool,
    moved: bool,
    /// Started under a platform-phased gesture (trackpad): stays latched through pointer
    /// movement and momentum without applying mouse-wheel slop.
    phased: bool,
}

/// Who has the deltas still to run, keyed by the gesture each belongs to: the gesture arriving
/// now, and, until they run, the older gesture whose queued deltas already had an owner.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub enum WheelRun {
    /// The arriving gesture has `owner`: its deltas go to it, and its first delta picks it
    /// afresh.
    Arriving(WheelOwner),
    /// Deltas of `gesture` still wait in the queue: `owner` takes them. The gesture arriving
    /// now has `arriving` of its own, which it picks when one of its deltas scrolls before
    /// those queued ones run.
    Waiting {
        gesture: Attempt,
        owner: WheelOwner,
        arriving: WheelOwner,
    },
}

impl Default for WheelRun {
    fn default() -> Self {
        WheelRun::Arriving(WheelOwner::default())
    }
}

impl WheelRun {
    /// Who has the gesture arriving now.
    fn arriving(&self) -> &WheelOwner {
        match self {
            WheelRun::Arriving(owner) => owner,
            WheelRun::Waiting { arriving, .. } => arriving,
        }
    }

    fn arriving_mut(&mut self) -> &mut WheelOwner {
        match self {
            WheelRun::Arriving(owner) => owner,
            WheelRun::Waiting { arriving, .. } => arriving,
        }
    }

    /// Who has `gesture`'s queued deltas, while the lock holds them.
    fn waiting(&self, gesture: Attempt) -> Option<&WheelOwner> {
        match self {
            WheelRun::Waiting {
                gesture: g, owner, ..
            } if *g == gesture => Some(owner),
            _ => None,
        }
    }

    fn waiting_mut(&mut self, gesture: Attempt) -> Option<&mut WheelOwner> {
        match self {
            WheelRun::Waiting {
                gesture: g, owner, ..
            } if *g == gesture => Some(owner),
            _ => None,
        }
    }
}

/// Who has the gesture `WheelLock` runs.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub enum WheelOwner {
    /// Nobody yet: accumulate opening diagonal motion until its axis is clear.
    Unpicked { dx: f32, dy: f32 },
    /// The `on_wheel` element that took the gesture's first delta and hears the rest.
    Handler(String),
    /// Scrolling vertically.
    Vertical,
    /// Scrolling the horizontal viewport the gesture began on, latched through the gesture
    /// and its momentum.
    Horizontal(NodeId),
}

impl Default for WheelOwner {
    fn default() -> Self {
        Self::Unpicked { dx: 0.0, dy: 0.0 }
    }
}

impl WheelOwner {
    /// Horizontal (`true`) or vertical, once a delta picked an axis.
    #[doc(hidden)] pub fn horizontal(&self) -> Option<bool> {
        match self {
            WheelOwner::Vertical => Some(false),
            WheelOwner::Horizontal(_) => Some(true),
            WheelOwner::Unpicked { .. } | WheelOwner::Handler(_) => None,
        }
    }
}

/// Whether the platform reports the gesture's phases, and when it last moved or ended.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum WheelPhase {
    /// No phases (a mouse wheel): a pause or a delta wholly on the other axis ends it. `at` is
    /// when its last delta came, `None` before the first.
    Unphased { at: Option<f64> },
    /// The platform began it at `at`: it holds the axis until it ends, however slowly it moves.
    Phased { at: f64 },
    /// The momentum of a phased gesture that ended, last moving at `at`. One that begins as
    /// momentum ends is a new touch (a finger caught the coasting content), not more momentum.
    Momentum { at: f64 },
    /// The platform ended it at `at`. `from` is the phase it had then: a gesture that started
    /// unphased still picks its axis afresh, and one that ended as momentum never begins its
    /// own momentum.
    Ended {
        at: f64,
        from: GestureKind,
        cancelled: bool,
    },
}

/// The phase a gesture had when the platform ended it.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum GestureKind {
    Unphased,
    Phased,
    Momentum,
}

impl Default for WheelPhase {
    fn default() -> Self {
        WheelPhase::Unphased { at: None }
    }
}

impl WheelPhase {
    /// The gesture is the momentum of one that ended, or ended as momentum.
    #[doc(hidden)] pub fn momentum(self) -> bool {
        matches!(
            self,
            WheelPhase::Momentum { .. }
                | WheelPhase::Ended {
                    from: GestureKind::Momentum,
                    ..
                }
        )
    }

    /// Whether the platform reports its phases: it has begun it, or it ended one that had.
    #[doc(hidden)] pub fn phased(self) -> bool {
        !matches!(
            self,
            WheelPhase::Unphased { .. }
                | WheelPhase::Ended {
                    from: GestureKind::Unphased,
                    ..
                }
        )
    }

    /// When its last delta came.
    #[doc(hidden)] pub fn at(self) -> Option<f64> {
        match self {
            WheelPhase::Unphased { at } => at,
            WheelPhase::Phased { at }
            | WheelPhase::Momentum { at }
            | WheelPhase::Ended { at, .. } => Some(at),
        }
    }

    /// When the platform ended it, while that is what happened last.
    #[doc(hidden)] pub fn ended(self) -> Option<f64> {
        match self {
            WheelPhase::Ended { at, .. } => Some(at),
            _ => None,
        }
    }

    /// When the platform ended it normally (not cancelled), so OS momentum may follow.
    fn ended_for_momentum(self) -> Option<f64> {
        match self {
            WheelPhase::Ended {
                at,
                cancelled: false,
                ..
            } => Some(at),
            _ => None,
        }
    }

    /// The same live phase, with its last delta at `now`.
    fn moving(self, now: f64) -> Self {
        match self {
            WheelPhase::Unphased { .. } => WheelPhase::Unphased { at: Some(now) },
            WheelPhase::Phased { .. } => WheelPhase::Phased { at: now },
            WheelPhase::Momentum { .. } => WheelPhase::Momentum { at: now },
            WheelPhase::Ended { .. } => self,
        }
    }
}

impl WheelLock {
    /// Whether a delta at `now` that is whole lines (`whole`) is a notch: the run it belongs to decides.
    #[doc(hidden)] pub fn notched(&mut self, now: f64, whole: bool, known: bool) -> bool {
        self.kind.step(now, whole, known)
    }

    /// Read-only preview of [`Self::notched`] so web wheel claim checks do not mutate `DeltaKind`.
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn would_be_notched(&self, now: f64, whole: bool, known: bool) -> bool {
        self.kind.preview(now, whole, known)
    }

    /// Who has the gesture arriving now: deltas of older gestures don't reach it.
    #[doc(hidden)] pub fn owner(&self) -> &WheelOwner {
        self.run.arriving()
    }

    /// Who has `gesture`'s deltas: the arriving gesture's own, or an older gesture's while its
    /// queued deltas still run.
    #[doc(hidden)] pub fn owner_of(&self, gesture: Attempt) -> Option<&WheelOwner> {
        if gesture == self.gesture {
            Some(self.run.arriving())
        } else {
            self.run.waiting(gesture)
        }
    }

    /// Who has `gesture`'s deltas becomes `owner`, giving a gesture the lock doesn't hold a
    /// fresh start of its own beside the arriving one's.
    fn policy_owner_of(&self, gesture: Attempt) -> Option<&WheelOwner> {
        self.policy_owners.iter().flatten().find(|(g, _, _)| *g == gesture).map(|(_, _, o)| o)
    }

    fn arriving_scroll_owner(&self) -> &WheelOwner {
        let owner = self.run.arriving();
        if matches!(owner, WheelOwner::Handler(_)) && let Some(s) = self.policy_owner_of(self.gesture) {
            s
        } else {
            owner
        }
    }

    /// Clears any parked scroll-axis state for `gesture` saved by `Tx::forward_wheel_event_to`.
    #[doc(hidden)] pub fn clear_policy_owner(&mut self, gesture: Attempt) {
        for slot in &mut self.policy_owners {
            if slot.as_ref().is_some_and(|(g, _, _)| *g == gesture) { *slot = None; }
        }
    }

    /// Takes parked scroll-axis state for `gesture`, returning it only when its target matches.
    #[doc(hidden)] pub fn take_policy_owner(&mut self, gesture: Attempt, target: NodeId) -> Option<WheelOwner> {
        let mut found = None;
        for slot in &mut self.policy_owners {
            if slot.as_ref().is_some_and(|(g, _, _)| *g == gesture)
                && let Some((_, saved_target, owner)) = slot.take()
                && saved_target == target
            {
                found = Some(owner);
            }
        }
        found
    }

    /// Restores `WheelOwner::Handler(handler)` while preserving `gesture`'s axis lock or subpixel delta.
    #[doc(hidden)] pub fn park_policy_handler(&mut self, gesture: Attempt, target: NodeId, handler: String) {
        let saved = self.owner_of(gesture).filter(|o| !matches!(o, WheelOwner::Handler(_))).cloned();
        self.set_owner(gesture, WheelOwner::Handler(handler));
        let Some(owner) = saved else { return };
        let waiting = match &self.run {
            WheelRun::Waiting { gesture: g, .. } => Some(*g),
            WheelRun::Arriving(_) => None,
        };
        for slot in &mut self.policy_owners {
            if slot.as_ref().is_some_and(|(g, _, _)| *g != self.gesture && Some(*g) != waiting) {
                *slot = None;
            }
        }
        if let Some(slot) = self.policy_owners.iter_mut().find(|s| s.is_none()) {
            *slot = Some((gesture, target, owner));
        }
    }

    #[doc(hidden)] pub fn set_owner(&mut self, gesture: Attempt, owner: WheelOwner) {
        self.clear_policy_owner(gesture);
        if gesture == self.gesture {
            *self.run.arriving_mut() = owner;
        } else {
            self.sync_gesture(gesture);
            if let Some(slot) = self.run.waiting_mut(gesture) {
                *slot = owner;
            }
        }
    }

    /// Whether the platform reports the phases of the gesture the lock runs.
    #[doc(hidden)] pub fn phased(&self) -> bool {
        self.phase.phased()
    }

    /// A delta of `gesture` runs: an owner the lock already holds for that gesture takes it, and
    /// any other queued gesture starts afresh, beside the arriving gesture's own owner.
    #[doc(hidden)] pub fn sync_gesture(&mut self, gesture: Attempt) {
        if gesture == self.gesture || self.run.waiting(gesture).is_some() {
            return;
        }
        let arriving = std::mem::take(self.run.arriving_mut());
        self.run = WheelRun::Waiting {
            gesture,
            owner: WheelOwner::default(),
            arriving,
        };
        for slot in &mut self.policy_owners {
            if slot.as_ref().is_some_and(|(g, _, _)| *g != self.gesture && *g != gesture) { *slot = None; }
        }
        for slot in &mut self.forward_curves {
            if slot.is_some_and(|(g, _)| g != self.gesture && g != gesture) { *slot = None; }
        }
    }

    /// The gesture is the momentum of one that ended (`WheelEvent::momentum`).
    #[doc(hidden)] pub fn momentum(&self) -> bool {
        self.phase.momentum()
    }

    /// Whether a platform-phased trackpad gesture or its OS momentum is currently active at `now`
    /// (deltas still arriving before `at + ACTIVE_GESTURE_IDLE` and not yet `Ended`).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn active_phased(&self, now: f64) -> bool {
        matches!(self.phase, WheelPhase::Phased { at } | WheelPhase::Momentum { at } if now < at + ACTIVE_GESTURE_IDLE)
    }

    /// Clock deadline until which an active phased trackpad/momentum gesture (or the brief
    /// `MOMENTUM_GAP` bridge immediately after a normal finger lift before OS momentum starts)
    /// carries content under a stationary pointer.
    #[inline]
    fn phased_hold_deadline(&self) -> Option<f64> {
        match self.phase {
            WheelPhase::Phased { at } | WheelPhase::Momentum { at } => Some(at + ACTIVE_GESTURE_IDLE),
            WheelPhase::Ended { at, from: GestureKind::Phased, cancelled: false } => Some(at + MOMENTUM_GAP),
            WheelPhase::Unphased { .. } | WheelPhase::Ended { .. } => None,
        }
    }

    /// Whether an active phased trackpad/momentum gesture (or the brief `MOMENTUM_GAP` bridge
    /// immediately after a normal finger lift before OS momentum starts) is currently carrying
    /// content under a stationary pointer at `now`.
    #[inline]
    fn phased_hold_window(&self, now: f64) -> bool {
        self.phased_hold_deadline()
            .is_some_and(|due| now + PHASED_HOLD_SLACK < due)
    }

    /// Whether `id` is the latched viewport being scrolled by an active phased trackpad/momentum
    /// gesture at `now` (used to hold hover under a stationary pointer until the gesture ends).
    #[doc(hidden)] pub fn phased_carries_viewport(&self, id: NodeId, now: f64) -> bool {
        if !self.phased_hold_window(now) {
            return false;
        }
        self.vertical.is_some_and(|v| v.phased && v.id == id)
            || matches!(self.arriving_scroll_owner(), WheelOwner::Horizontal(h) if *h == id)
    }

    /// Whether any latched viewport is carried by an active phased trackpad/momentum gesture at `now`.
    #[inline]
    #[doc(hidden)] pub fn phased_carrying(&self, now: f64) -> bool {
        self.phased_hover_hold_due(now).is_some()
    }

    /// Clock deadline when the phased trackpad hover hold should wake once to re-sync hover if
    /// no further deltas or OS momentum arrive.
    #[doc(hidden)] pub fn phased_hover_hold_due(&self, now: f64) -> Option<f64> {
        let due = self.phased_hold_deadline()?;
        (now + PHASED_HOLD_SLACK < due
            && (self.vertical.is_some_and(|v| v.phased)
                || matches!(self.arriving_scroll_owner(), WheelOwner::Horizontal(_))))
            .then_some(due)
    }

    /// The next gesture starts, unphased. Only an owner whose gesture still has a delta waiting
    /// for `on_wheel` handlers keeps its place: `pending` is the gesture the oldest queued delta
    /// belongs to, so one that has run its last delta gives its owner up.
    #[doc(hidden)] pub fn restart(&mut self, pending: Option<Attempt>) {
        let arriving = self.gesture;
        let mut run = std::mem::take(&mut self.run);
        self.gesture = self.seq.next();
        self.phase = WheelPhase::Unphased { at: None };
        self.mods = None;
        self.run = match pending {
            None => WheelRun::Arriving(WheelOwner::default()),
            Some(next) if next == arriving => WheelRun::Waiting {
                gesture: next,
                owner: std::mem::take(run.arriving_mut()),
                arriving: WheelOwner::default(),
            },
            Some(next) => WheelRun::Waiting {
                gesture: next,
                owner: run
                    .waiting_mut(next)
                    .map(std::mem::take)
                    .unwrap_or_default(),
                arriving: WheelOwner::default(),
            },
        };
        for slot in &mut self.policy_owners {
            if slot.as_ref().is_some_and(|(g, _, _)| Some(*g) != pending) { *slot = None; }
        }
        for slot in &mut self.forward_curves {
            if slot.is_some_and(|(g, _)| Some(g) != pending) { *slot = None; }
        }
    }

    /// The axis `gesture`'s owner keeps for a delta (dx, dy): horizontal (`true`) or vertical, or
    /// `None` when it picks afresh. `phased` is the delta's own gesture's policy: without phases,
    /// a delta wholly on the other axis is another wheel turning (Shift let go, a tilt, a second
    /// device).
    #[doc(hidden)] pub fn keeps_axis(
        &self,
        gesture: Attempt,
        dx: f32,
        dy: f32,
        phased: bool,
    ) -> Option<bool> {
        let h = self.owner_of(gesture)?.horizontal()?;
        (phased || if h { dx != 0.0 } else { dy != 0.0 }).then_some(h)
    }

    /// A delta picked afresh: the horizontal viewport under it (`across`), else vertical.
    /// Returns whether it scrolls horizontally.
    #[doc(hidden)] pub fn repick(&mut self, gesture: Attempt, across: Option<NodeId>) -> bool {
        self.set_owner(
            gesture,
            across.map_or(WheelOwner::Vertical, WheelOwner::Horizontal),
        );
        across.is_some()
    }

    /// A delta arrived at `now`, on (dx, dy) points: a gesture idle too long, ended, with
    /// different modifiers, or wholly on the other axis (Shift let go, a tilt, a second wheel),
    /// is over, and this delta starts the next.
    #[doc(hidden)] pub fn delta(
        &mut self,
        now: f64,
        dx: f32,
        dy: f32,
        mods: crate::Mods,
        pending: Option<Attempt>,
    ) -> bool {
        self.delta_with_flip(now, dx, dy, mods, pending, true)
    }

    /// Variant of [`Self::delta`] that suppresses unphased perpendicular-axis resets when
    /// `allow_flip` is false (continuous web trackpad wobble during a claimed swipe).
    #[doc(hidden)] pub fn delta_with_flip(
        &mut self,
        now: f64,
        dx: f32,
        dy: f32,
        mods: crate::Mods,
        pending: Option<Attempt>,
        allow_flip: bool,
    ) -> bool {
        if !now.is_finite() {
            return false;
        }
        let dx = if dx.is_finite() { dx } else { 0.0 };
        let dy = if dy.is_finite() { dy } else { 0.0 };
        let phased = self.phase.phased();
        let idle = if phased { PHASED_IDLE } else { WHEEL_IDLE };
        let flipped = allow_flip
            && !phased
            && self
                .run
                .arriving()
                .horizontal()
                .is_some_and(|h| if h { dx == 0.0 } else { dy == 0.0 });
        let mods_changed = !phased && self.mods.is_some_and(|m| m != mods);
        let ended = self.phase.ended().is_some();
        let stale =
            ended || self.phase.at().is_none_or(|a| now - a > idle) || flipped || mods_changed;
        if stale {
            if phased || ended || mods_changed {
                self.vertical = None;
            }
            self.restart(pending);
        }
        self.mods = Some(mods);
        self.phase = self.phase.moving(now);
        stale && phased && !ended
    }

    /// The viewport a vertical delta `dy` at (x, y) at `now` keeps to, when it continues the run.
    /// A platform-phased gesture (trackpad) stays latched across pointer movement until it ends
    /// (Chromium's `MouseWheelPhaseHandler` only applies `kWheelLatchingSlopRegion` and
    /// `HasDifferentModifiers` to timer-based unphased mouse-wheel runs).
    #[doc(hidden)] pub fn vertical_run(
        &self,
        now: f64,
        x: f32,
        y: f32,
        dy: f32,
        mods: crate::Mods,
        phased: bool,
    ) -> Option<NodeId> {
        let run = self.vertical?;
        let continues = if run.phased && phased {
            now - run.at <= PHASED_IDLE && (run.moved || (dy < 0.0) == run.down)
        } else if !run.phased && !phased {
            now - run.at <= RUN_IDLE
                && (x - run.x).hypot(y - run.y) < RUN_SLOP
                && run.mods == mods
                && (run.moved || (dy < 0.0) == run.down)
        } else {
            false
        };
        continues.then_some(run.id)
    }

    /// A vertical delta `dy` at (x, y) at `now` scrolled viewport `id` (`moved`: it moved it);
    /// `continued`, as part of the run, or else starting one.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn ran_vertical(
        &mut self,
        id: NodeId,
        now: f64,
        x: f32,
        y: f32,
        dy: f32,
        mods: crate::Mods,
        phased: bool,
        moved: bool,
        continued: bool,
    ) {
        match &mut self.vertical {
            Some(run) if continued => run.at = now,
            _ => {
                self.vertical = Some(VerticalRun {
                    id,
                    at: now,
                    x,
                    y,
                    mods,
                    down: dy < 0.0,
                    moved,
                    phased,
                });
            }
        }
    }

    /// Whether an active precise-wheel/trackpad run is latched to `id` within `RUN_IDLE`.
    #[inline]
    #[doc(hidden)] pub fn wheel_precise_on(&self, id: NodeId, now: f64) -> bool {
        matches!(self.kind, DeltaKind::Precise { at } if now - at <= RUN_IDLE)
            && self.vertical.is_some_and(|v| v.id == id)
    }

    /// No viewport takes the run: the next delta starts afresh.
    #[doc(hidden)] pub fn end_vertical(&mut self) {
        self.vertical = None;
    }

    /// The platform began a gesture at `now`: its first delta picks the axis afresh, unless it
    /// is the momentum of one that just ended (`os_momentum`: macOS sends its own momentum phase;
    /// hosts with synthesized momentum start a fresh gesture on every `Began`).
    #[doc(hidden)] pub fn began(&mut self, now: f64, active: bool, queued: bool, pending: Option<Attempt>, os_momentum: bool) {
        self.began_with_momentum(now, active, queued, pending, os_momentum, None);
    }

    /// Variant of [`Self::began`] honoring an explicit momentum flag (`None` infers via [`MOMENTUM_GAP`]).
    #[doc(hidden)] pub fn began_with_momentum(&mut self, now: f64, active: bool, queued: bool, pending: Option<Attempt>, os_momentum: bool, explicit: Option<bool>) {
        let can_continue = !self.phase.momentum() && (active || queued);
        let ended = self.phase.ended_for_momentum();
        let (momentum, keep_run) = match explicit {
            Some(true) => (true, can_continue && ended.is_some()),
            Some(false) => (false, false),
            None => {
                let m = os_momentum && can_continue && ended.is_some_and(|e| now - e <= MOMENTUM_GAP);
                (m, m)
            }
        };
        // A new touch (or standalone momentum) is a new run; continuing momentum keeps its run.
        if !keep_run {
            self.restart(pending);
            self.vertical = None;
        }
        self.phase = if momentum { WheelPhase::Momentum { at: now } } else { WheelPhase::Phased { at: now } };
    }

    /// The platform ended (or cancelled) the gesture at `now`, keeping the phase it had.
    #[doc(hidden)] pub fn ended_at(&mut self, now: f64, cancelled: bool) {
        if let WheelPhase::Ended { cancelled: prev, .. } = &mut self.phase {
            *prev |= cancelled;
            return;
        }
        let from = match self.phase {
            WheelPhase::Unphased { .. } => GestureKind::Unphased,
            WheelPhase::Phased { .. } => GestureKind::Phased,
            WheelPhase::Momentum { .. } => GestureKind::Momentum,
            WheelPhase::Ended { .. } => unreachable!(),
        };
        self.phase = WheelPhase::Ended {
            at: now,
            from,
            cancelled,
        };
    }

    /// Timestamp and cancellation flag when the gesture is currently ended.
    #[doc(hidden)] pub fn ended_state(&self) -> Option<(f64, bool)> {
        match self.phase {
            WheelPhase::Ended { at, cancelled, .. } => Some((at, cancelled)),
            _ => None,
        }
    }

    /// Restarts an unphased gesture at `now` with `mods` (e.g. a discrete perpendicular notch
    /// or vertical edge reversal after an unclaimed web wheel gesture).
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn restart_unphased(&mut self, now: f64, mods: crate::Mods, pending: Option<Attempt>) {
        self.restart(pending);
        self.mods = Some(mods);
        self.phase = WheelPhase::Unphased { at: Some(now) };
    }

    /// The window lost the pointer or focus: a gesture in progress won't report its end here.
    #[doc(hidden)] pub fn lost(&mut self, pending: Option<Attempt>) {
        self.restart(pending);
        self.vertical = None;
    }

    /// Records the wheel gestures remaining in a newly detached action-drain batch.
    #[doc(hidden)] pub fn begin_wheel_drain(&mut self, gestures: impl IntoIterator<Item = Attempt>) {
        self.draining_wheels.clear();
        for gesture in gestures {
            if let Some((last, count)) = self.draining_wheels.back_mut()
                && *last == gesture
            {
                *count = count.saturating_add(1);
            } else {
                self.draining_wheels.push_back((gesture, 1));
            }
        }
    }

    /// Removes one wheel action of `gesture` when popped from the detached drain batch.
    #[doc(hidden)] pub fn take_draining_wheel(&mut self, gesture: Attempt) {
        if let Some((front, count)) = self.draining_wheels.front_mut()
            && *front == gesture
        {
            *count -= 1;
            if *count == 0 {
                self.draining_wheels.pop_front();
            }
        } else if let Some(pos) = self.draining_wheels.iter().position(|(g, _)| *g == gesture) {
            self.draining_wheels[pos].1 -= 1;
            if self.draining_wheels[pos].1 == 0 {
                self.draining_wheels.remove(pos);
            }
        }
    }

    /// Clears detached-batch wheel tracking when the drain pass exits.
    #[inline]
    #[doc(hidden)] pub fn clear_wheel_drain(&mut self) {
        self.draining_wheels.clear();
    }

    /// Oldest wheel gesture still waiting in the detached drain batch, if any.
    #[inline]
    #[doc(hidden)] pub fn draining_wheel_pending(&self) -> Option<Attempt> {
        self.draining_wheels.front().map(|&(g, _)| g)
    }

    /// Whether a wheel action of `of` (or any gesture) still waits in the detached drain batch.
    #[inline]
    #[doc(hidden)] pub fn draining_wheel_queued(&self, of: Option<Attempt>) -> bool {
        match of {
            None => !self.draining_wheels.is_empty(),
            Some(of) => self.draining_wheels.iter().any(|&(g, _)| g == of),
        }
    }
}
