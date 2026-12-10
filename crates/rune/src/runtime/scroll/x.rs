//! Horizontal scrolling for `El::scroll_x` and `El::scroll_xy` viewports: the axis a wheel or
//! trackpad gesture locks to, Shift with a mouse wheel, momentum, `Tx::scroll_into_view` and
//! `Tx::scroll_to_x` on x.
//!
//! A gesture moves one axis, picked after opening diagonal motion clears a small slop, as
//! AppKit's predominant-axis scrolling does: mostly horizontal goes to the innermost horizontal viewport under the pointer, else to
//! the innermost vertical one, and a diagonal never moves both. The gesture keeps that axis
//! wherever the pointer ends up, as AppKit latches a gesture to the view it began on: one that
//! began outside any horizontal viewport stays vertical when the content scrolls one under the
//! pointer. Without phases (a mouse wheel), only a pause or a delta wholly on the other axis
//! ends the lock, so Shift + wheel and then the plain wheel each scroll at once.
use super::*;
use crate::machine::{Attempt, Seq};

/// Seconds without a delta after which the next one starts a new gesture, where the platform
/// reports no phases (a mouse wheel, most trackpads off macOS).
const WHEEL_IDLE: f64 = 0.1;
/// Seconds without a delta after which a gesture the platform began counts as over, should its
/// end never come (the window lost the pointer or focus mid-gesture).
const PHASED_IDLE: f64 = 1.0;
/// A gesture that begins within this many seconds of one ending is its momentum (AppKit
/// reports momentum as a phase of its own), so it keeps the axis.
const MOMENTUM_GAP: f64 = 0.05;
/// Seconds without a delta while a phased trackpad or OS-momentum gesture stays hot for
/// display-link pacing and hover hold (long enough to bridge slow momentum tails, short enough
/// that fingers resting motionless or a missed `Ended` event release cleanly).
const ACTIVE_GESTURE_IDLE: f64 = 0.2;
/// A run of vertical deltas stays with the viewport it began on while each comes within this
/// many seconds of the last and the pointer within this many points of where it began, as
/// Chromium latches a wheel's scroll (`content/browser/renderer_host/input/
/// mouse_wheel_phase_handler.cc`: `kDefaultMouseWheelLatchingTransaction`, `kWheelLatchingSlopRegion`).
const RUN_IDLE: f64 = 0.5;
const RUN_SLOP: f32 = 10.0;

/// The wheel or trackpad gesture in progress, and who has it. Its phase carries when its last
/// delta came and, once the platform ended it, when that was: one fact, in one place.
#[derive(Debug, Default)]
pub(in crate::runtime) struct WheelLock {
    seq: Seq,
    /// The gesture deltas arriving now belong to: a new one whenever a gesture starts or the
    /// window loses the gesture.
    pub(in crate::runtime) gesture: Attempt,
    /// Who has the gesture's deltas: the arriving gesture's owner, or the previous gesture's
    /// while deltas of it still wait in the queue for `on_wheel` handlers.
    run: WheelRun,
    phase: WheelPhase,
    /// Modifiers of the unphased gesture in progress: changing modifiers ends the timer-based
    /// wheel sequence, as Chromium's `MouseWheelPhaseHandler::HasDifferentModifiers` does.
    mods: Option<crate::Mods>,
    /// The vertical viewport the current run of deltas scrolls, once one has.
    vertical: Option<VerticalRun>,
    /// Whether the current run of deltas is a notched wheel's.
    kind: DeltaKind,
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
    Notched { at: f64 },
    Precise { at: f64 },
}

impl DeltaKind {
    /// A delta at `now`, whole lines (`whole`) or not: what the run it belongs to is.
    fn step(&mut self, now: f64, whole: bool) -> bool {
        let notched = match *self {
            DeltaKind::Notched { at } | DeltaKind::Precise { at } if now - at > RUN_IDLE => whole,
            // A fraction ends a run of whole lines' easing: a touchpad swipe whose first delta was
            // exactly a line is precise from its first fraction on.
            DeltaKind::Notched { .. } => whole,
            DeltaKind::Precise { .. } => false,
            DeltaKind::Idle => whole,
        };
        *self = if notched { DeltaKind::Notched { at: now } } else { DeltaKind::Precise { at: now } };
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
enum WheelRun {
    /// The arriving gesture has `owner`: its deltas go to it, and its first delta picks it
    /// afresh.
    Arriving(WheelOwner),
    /// Deltas of `gesture` still wait in the queue: `owner` takes them. The gesture arriving
    /// now has `arriving` of its own, which it picks when one of its deltas scrolls before
    /// those queued ones run.
    Waiting { gesture: Attempt, owner: WheelOwner, arriving: WheelOwner },
}

impl Default for WheelRun {
    fn default() -> Self { WheelRun::Arriving(WheelOwner::default()) }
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
            WheelRun::Waiting { gesture: g, owner, .. } if *g == gesture => Some(owner),
            _ => None,
        }
    }

    fn waiting_mut(&mut self, gesture: Attempt) -> Option<&mut WheelOwner> {
        match self {
            WheelRun::Waiting { gesture: g, owner, .. } if *g == gesture => Some(owner),
            _ => None,
        }
    }
}

/// Who has the gesture `WheelLock` runs.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::runtime) enum WheelOwner {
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
    fn default() -> Self { Self::Unpicked { dx: 0.0, dy: 0.0 } }
}

impl WheelOwner {
    /// Horizontal (`true`) or vertical, once a delta picked an axis.
    fn horizontal(&self) -> Option<bool> {
        match self {
            WheelOwner::Vertical => Some(false),
            WheelOwner::Horizontal(_) => Some(true),
            WheelOwner::Unpicked { .. } | WheelOwner::Handler(_) => None,
        }
    }
}

/// Whether the platform reports the gesture's phases, and when it last moved or ended.
#[derive(Clone, Copy, Debug, PartialEq)]
enum WheelPhase {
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
    Ended { at: f64, from: GestureKind, cancelled: bool },
}

/// The phase a gesture had when the platform ended it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum GestureKind {
    Unphased,
    Phased,
    Momentum,
}

impl Default for WheelPhase {
    fn default() -> Self { WheelPhase::Unphased { at: None } }
}

impl WheelPhase {
    /// The gesture is the momentum of one that ended, or ended as momentum.
    fn momentum(self) -> bool {
        matches!(self, WheelPhase::Momentum { .. } | WheelPhase::Ended { from: GestureKind::Momentum, .. })
    }

    /// Whether the platform reports its phases: it has begun it, or it ended one that had.
    fn phased(self) -> bool {
        !matches!(self, WheelPhase::Unphased { .. } | WheelPhase::Ended { from: GestureKind::Unphased, .. })
    }

    /// When its last delta came.
    fn at(self) -> Option<f64> {
        match self {
            WheelPhase::Unphased { at } => at,
            WheelPhase::Phased { at } | WheelPhase::Momentum { at } | WheelPhase::Ended { at, .. } => Some(at),
        }
    }

    /// When the platform ended it, while that is what happened last.
    fn ended(self) -> Option<f64> { match self { WheelPhase::Ended { at, .. } => Some(at), _ => None } }
    /// When the platform ended it normally (not cancelled), so OS momentum may follow.
    fn ended_for_momentum(self) -> Option<f64> { match self { WheelPhase::Ended { at, cancelled: false, .. } => Some(at), _ => None } }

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
    pub(in crate::runtime) fn notched(&mut self, now: f64, whole: bool) -> bool { self.kind.step(now, whole) }

    /// Who has the gesture arriving now: deltas of older gestures don't reach it.
    pub(in crate::runtime) fn owner(&self) -> &WheelOwner { self.run.arriving() }

    /// Who has `gesture`'s deltas: the arriving gesture's own, or an older gesture's while its
    /// queued deltas still run.
    pub(in crate::runtime) fn owner_of(&self, gesture: Attempt) -> Option<&WheelOwner> {
        if gesture == self.gesture { Some(self.run.arriving()) } else { self.run.waiting(gesture) }
    }

    /// Who has `gesture`'s deltas becomes `owner`, giving a gesture the lock doesn't hold a
    /// fresh start of its own beside the arriving one's.
    pub(in crate::runtime) fn set_owner(&mut self, gesture: Attempt, owner: WheelOwner) {
        if gesture == self.gesture {
            *self.run.arriving_mut() = owner;
        } else {
            self.sync_gesture(gesture);
            if let Some(slot) = self.run.waiting_mut(gesture) { *slot = owner; }
        }
    }

    /// Whether the platform reports the phases of the gesture the lock runs.
    pub(in crate::runtime) fn phased(&self) -> bool { self.phase.phased() }

    /// A delta of `gesture` runs: an owner the lock already holds for that gesture takes it, and
    /// any other queued gesture starts afresh, beside the arriving gesture's own owner.
    pub(in crate::runtime) fn sync_gesture(&mut self, gesture: Attempt) {
        if gesture == self.gesture || self.run.waiting(gesture).is_some() { return; }
        let arriving = std::mem::take(self.run.arriving_mut());
        self.run = WheelRun::Waiting { gesture, owner: WheelOwner::default(), arriving };
    }

    /// The gesture is the momentum of one that ended (`WheelEvent::momentum`).
    pub(in crate::runtime) fn momentum(&self) -> bool { self.phase.momentum() }

    /// Whether a platform-phased trackpad gesture or its OS momentum is currently active at `now`
    /// (deltas still arriving within `ACTIVE_GESTURE_IDLE` and not yet `Ended`).
    pub(in crate::runtime) fn active_phased(&self, now: f64) -> bool {
        matches!(self.phase, WheelPhase::Phased { at } | WheelPhase::Momentum { at } if now - at <= ACTIVE_GESTURE_IDLE)
    }

    /// Whether an active phased trackpad/momentum gesture (or the brief `MOMENTUM_GAP` bridge
    /// immediately after a normal finger lift before OS momentum starts) is currently carrying
    /// content under a stationary pointer at `now`.
    fn phased_hold_window(&self, now: f64) -> bool {
        match self.phase {
            WheelPhase::Phased { at } | WheelPhase::Momentum { at } => now - at < ACTIVE_GESTURE_IDLE,
            WheelPhase::Ended { at, from: GestureKind::Phased, cancelled: false } => now - at < MOMENTUM_GAP,
            WheelPhase::Unphased { .. } | WheelPhase::Ended { .. } => false,
        }
    }

    /// Whether `id` is the latched viewport being scrolled by an active phased trackpad/momentum
    /// gesture at `now` (used to hold hover under a stationary pointer until the gesture ends).
    pub(in crate::runtime) fn phased_carries_viewport(&self, id: NodeId, now: f64) -> bool {
        if !self.phased_hold_window(now) {
            return false;
        }
        self.vertical.is_some_and(|v| v.phased && v.id == id)
            || matches!(self.run.arriving(), WheelOwner::Horizontal(h) if *h == id)
    }

    /// Whether any latched viewport is carried by an active phased trackpad/momentum gesture at `now`.
    pub(in crate::runtime) fn phased_carrying(&self, now: f64) -> bool {
        if !self.phased_hold_window(now) {
            return false;
        }
        self.vertical.is_some_and(|v| v.phased)
            || matches!(self.run.arriving(), WheelOwner::Horizontal(_))
    }

    /// Clock deadline when the phased trackpad hover hold should wake once to re-sync hover if
    /// no further deltas or OS momentum arrive.
    pub(in crate::runtime) fn phased_hover_hold_due(&self, now: f64) -> Option<f64> {
        if !self.phased_carrying(now) {
            return None;
        }
        match self.phase {
            WheelPhase::Phased { at } | WheelPhase::Momentum { at } => Some(at + ACTIVE_GESTURE_IDLE),
            WheelPhase::Ended { at, from: GestureKind::Phased, cancelled: false } => Some(at + MOMENTUM_GAP),
            WheelPhase::Unphased { .. } | WheelPhase::Ended { .. } => None,
        }
    }

    /// The next gesture starts, unphased. Only an owner whose gesture still has a delta waiting
    /// for `on_wheel` handlers keeps its place: `pending` is the gesture the oldest queued delta
    /// belongs to, so one that has run its last delta gives its owner up.
    fn restart(&mut self, pending: Option<Attempt>) {
        let arriving = self.gesture;
        let mut run = std::mem::take(&mut self.run);
        self.gesture = self.seq.next();
        self.phase = WheelPhase::Unphased { at: None };
        self.mods = None;
        self.run = match pending {
            None => WheelRun::Arriving(WheelOwner::default()),
            Some(next) if next == arriving => {
                WheelRun::Waiting { gesture: next, owner: std::mem::take(run.arriving_mut()), arriving: WheelOwner::default() }
            }
            Some(next) => WheelRun::Waiting {
                gesture: next,
                owner: run.waiting_mut(next).map(std::mem::take).unwrap_or_default(),
                arriving: WheelOwner::default(),
            },
        };
    }

    /// The axis `gesture`'s owner keeps for a delta (dx, dy): horizontal (`true`) or vertical, or
    /// `None` when it picks afresh. `phased` is the delta's own gesture's policy: without phases,
    /// a delta wholly on the other axis is another wheel turning (Shift let go, a tilt, a second
    /// device).
    fn keeps_axis(&self, gesture: Attempt, dx: f32, dy: f32, phased: bool) -> Option<bool> {
        let h = self.owner_of(gesture)?.horizontal()?;
        (phased || if h { dx != 0.0 } else { dy != 0.0 }).then_some(h)
    }

    /// A delta picked afresh: the horizontal viewport under it (`across`), else vertical.
    /// Returns whether it scrolls horizontally.
    fn repick(&mut self, gesture: Attempt, across: Option<NodeId>) -> bool {
        self.set_owner(gesture, across.map_or(WheelOwner::Vertical, WheelOwner::Horizontal));
        across.is_some()
    }

    /// A delta arrived at `now`, on (dx, dy) points: a gesture idle too long, ended, with
    /// different modifiers, or wholly on the other axis (Shift let go, a tilt, a second wheel),
    /// is over, and this delta starts the next.
    fn delta(&mut self, now: f64, dx: f32, dy: f32, mods: crate::Mods, pending: Option<Attempt>) -> bool {
        let phased = self.phase.phased();
        let idle = if phased { PHASED_IDLE } else { WHEEL_IDLE };
        let flipped = !phased && self.run.arriving().horizontal().is_some_and(|h| if h { dx == 0.0 } else { dy == 0.0 });
        let mods_changed = !phased && self.mods.is_some_and(|m| m != mods);
        let ended = self.phase.ended().is_some();
        let stale = ended || self.phase.at().is_none_or(|a| now - a > idle) || flipped || mods_changed;
        if stale {
            if phased || ended || mods_changed { self.vertical = None; }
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
    pub(in crate::runtime) fn vertical_run(&self, now: f64, x: f32, y: f32, dy: f32, mods: crate::Mods, phased: bool) -> Option<NodeId> {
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
    pub(in crate::runtime) fn ran_vertical(&mut self, id: NodeId, now: f64, x: f32, y: f32, dy: f32, mods: crate::Mods, phased: bool, moved: bool, continued: bool) {
        match &mut self.vertical {
            Some(run) if continued => run.at = now,
            _ => self.vertical = Some(VerticalRun { id, at: now, x, y, mods, down: dy < 0.0, moved, phased }),
        }
    }

    /// No viewport takes the run: the next delta starts afresh.
    pub(in crate::runtime) fn end_vertical(&mut self) { self.vertical = None; }

    /// The platform began a gesture at `now`: its first delta picks the axis afresh, unless it
    /// is the momentum of one that just ended (`os_momentum`: macOS sends its own momentum phase;
    /// hosts with synthesized momentum start a fresh gesture on every `Began`).
    fn began(&mut self, now: f64, active: bool, queued: bool, pending: Option<Attempt>, os_momentum: bool) {
        let momentum = os_momentum && !self.phase.momentum() && (active || queued) && self.phase.ended_for_momentum().is_some_and(|e| now - e <= MOMENTUM_GAP);
        // A new touch is a new run; its momentum keeps the one it has.
        if !momentum { self.restart(pending); self.vertical = None; }
        self.phase = if momentum { WheelPhase::Momentum { at: now } } else { WheelPhase::Phased { at: now } };
    }

    /// The platform ended (or cancelled) the gesture at `now`, keeping the phase it had.
    fn ended_at(&mut self, now: f64, cancelled: bool) {
        let from = match self.phase {
            WheelPhase::Unphased { .. } => GestureKind::Unphased,
            WheelPhase::Phased { .. } => GestureKind::Phased,
            WheelPhase::Momentum { .. } => GestureKind::Momentum,
            WheelPhase::Ended { from, .. } => from,
        };
        self.phase = WheelPhase::Ended { at: now, from, cancelled };
    }

    /// The window lost the pointer or focus: a gesture in progress won't report its end here.
    fn lost(&mut self, pending: Option<Attempt>) { self.restart(pending); self.vertical = None; }
}

/// A wheel event's routed `(dx, dy, unrouted_dy)` in points, positive moving content right and
/// down. With Shift, a delta with no horizontal part turns horizontal (returning the pre-shift
/// vertical delta when non-zero), as browsers and Windows and Linux apps do for a mouse wheel.
/// macOS turns it itself (`shift` is false there), and a delta that already has a horizontal part
/// was turned by the system or comes from a trackpad.
pub(crate) fn wheel_delta_routed(delta: winit::event::MouseScrollDelta, scale: f32, shift: bool, line_points: f32) -> (f32, f32, Option<f32>) {
    let (dx, dy) = match delta {
        winit::event::MouseScrollDelta::PixelDelta(p) => (p.x as f32 / scale, p.y as f32 / scale),
        winit::event::MouseScrollDelta::LineDelta(x, y) => (x * line_points, y * line_points),
    };
    if shift && dx == 0.0 { (dy, 0.0, (dy != 0.0).then_some(dy)) } else { (dx, dy, None) }
}

#[cfg(test)]
pub(crate) fn wheel_delta(delta: winit::event::MouseScrollDelta, scale: f32, shift: bool, line_points: f32) -> (f32, f32) {
    let (dx, dy, _) = wheel_delta_routed(delta, scale, shift, line_points);
    (dx, dy)
}

// Chromium 152: ui/events/event.cc (kWheelDelta on Linux), ui/events/x/events_x_utils.cc
// (XI2 scroll increments), ui/events/cocoa/cocoa_event_utils.h (kScrollbarPixelsPerCocoaTick)
// and cc/input/scroll_utils.h (kPixelsPerLineStep for browser line units).
#[cfg(any(not(target_os = "windows"), test))]
pub(crate) const LINE_POINTS: f32 = if cfg!(target_os = "linux") { 120.0 } else { 40.0 };

#[cfg(any(target_os = "windows", test))]
impl RuntimeCore {
    /// Resolves Windows `LineDelta` points per notch from an `SPI_GETWHEELSCROLLLINES` /
    /// `SPI_GETWHEELSCROLLCHARS` `count`: `(routed_points, vertical_points, page)`.
    pub(crate) fn resolve_windows_wheel_points(&self, delta: winit::event::MouseScrollDelta, count: u32, shift: bool) -> (f32, f32, bool) {
        let winit::event::MouseScrollDelta::LineDelta(x, y) = delta else { return (0.0, 0.0, false) };
        let horizontal = x != 0.0;
        // Chromium 152: ui/events/blink/web_input_event_builders_win.cc, WebMouseWheelEventBuilder.
        const POINTS_PER_SCROLL_LINE: f32 = 100.0 / 3.0;
        if !horizontal && count == u32::MAX {
            // WHEEL_PAGESCROLL: cc/input/input_handler.cc, ResolveScrollGranularityToPixels,
            // uses the smaller of the scroller and the window. Clamp after applying the ticks.
            let page_for = |horiz: bool| {
                const PAGE_FRACTION: f32 = 0.875;
                let viewport = self.pointer().and_then(|(px, py)| self.scroll_at_axis(px, py, horiz))
                    .and_then(|id| self.tree.node_index.get(&id)).map(|&i| self.tree.nodes[i].local);
                let (window, scroller) = if horiz { (self.viewport.0, viewport.map(|r| r.w)) } else { (self.viewport.1, viewport.map(|r| r.h)) };
                let page = scroller.unwrap_or(window).min(window) * self.zoom() * PAGE_FRACTION;
                if y == 0.0 { 0.0 } else { page.max(1.0 / y.abs()) }
            };
            let v_points = page_for(false);
            (if shift { page_for(true) } else { v_points }, v_points, true)
        } else {
            let pts = count as f32 * POINTS_PER_SCROLL_LINE;
            (pts, pts, false)
        }
    }
}

#[cfg(target_os = "windows")]
impl RuntimeCore {
    #[allow(unsafe_code)]
    pub(crate) fn windows_wheel_points(&self, delta: winit::event::MouseScrollDelta, shift: bool) -> (f32, f32, bool) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETWHEELSCROLLCHARS, SPI_GETWHEELSCROLLLINES};
        let winit::event::MouseScrollDelta::LineDelta(x, _) = delta else { return (0.0, 0.0, false) };
        let (setting, default) = if x != 0.0 { (SPI_GETWHEELSCROLLCHARS, 1u32) } else { (SPI_GETWHEELSCROLLLINES, 3u32) };
        let mut count = default;
        // SAFETY: both SPI queries write one UINT. Read per event so Settings changes apply immediately.
        if unsafe { SystemParametersInfoW(setting, 0, (&raw mut count).cast(), 0) } == 0 { count = default; }
        self.resolve_windows_wheel_points(delta, count, shift)
    }
}

/// Whether Shift turns the wheel on this platform (macOS does it before the app sees the event).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) const SHIFT_TURNS_WHEEL: bool = !cfg!(target_os = "macos");

/// Scroll delta after Chromium's Shift + vertical wheel horizontal turn
/// (`MouseWheelEventQueue::ProcessMouseWheelAck` / `GetPlatformSpecificDefaultEventAction`):
/// turns a purely-vertical Shift wheel (without Ctrl) horizontal when a host has not already
/// swapped `dx`. On macOS, a real Shift + trackpad (`precise == true`) stays vertical while a
/// Shift + mouse wheel (`!precise`) turns horizontal so headless/scripted calls match.
pub(in crate::runtime) fn shift_scroll_delta(ev: crate::WheelEvent) -> (f32, f32) {
    if ev.mods.shift && !ev.mods.ctrl && ev.dx == 0.0 && ev.dy != 0.0 && (SHIFT_TURNS_WHEEL || !ev.precise) {
        (ev.dy, 0.0)
    } else {
        (ev.dx, ev.dy)
    }
}

impl ScrollState {
    /// The offset, velocity and limit on one axis.
    pub(in crate::runtime) fn axis(&mut self, horizontal: bool) -> (&mut f64, f64) {
        if horizontal { (&mut self.x.offset, self.x.max) } else { (&mut self.offset, self.max) }
    }
}

impl requests::ScrollTables {
    /// A delta arrived: a gesture idle too long, or ended and not followed by its momentum,
    /// is over, and this delta starts the next. Without phases, a modifier change or a delta
    /// wholly on the other axis (Shift let go, a tilt, a second wheel) also starts a new gesture.
    #[inline]
    pub(in crate::runtime) fn wheel_delta(&mut self, now: f64, dx: f32, dy: f32, mods: crate::Mods, pending: Option<Attempt>) -> bool {
        self.drop_holds();
        self.wheel_lock.delta(now, dx, dy, mods, pending)
    }

    #[inline]
    pub(super) fn wheel_began_at(&mut self, now: f64, queued: bool, pending: Option<Attempt>) {
        let active = !matches!(self.wheel_lock.owner(), WheelOwner::Unpicked { .. });
        let os_momentum = !self.trackpad_momentum();
        self.wheel_lock.began(now, active, queued, pending, os_momentum);
    }

    #[inline]
    pub(super) fn wheel_ended_at(&mut self, now: f64, cancelled: bool) {
        self.wheel_lock.ended_at(now, cancelled);
    }

    #[inline]
    pub(super) fn wheel_lost(&mut self, pending: Option<Attempt>) {
        self.wheel_lock.lost(pending);
    }

    /// Steps viewport `id`'s horizontal limit and momentum once `overflow` is known.
    pub(super) fn step_x_state(&mut self, id: NodeId, overflow: f64, dt: f32, catch_up: bool, scale: f64, land_wheel: bool) -> bool {
        let Some(st) = self.scrolls.get_mut(&id) else { return false };
        st.x.max = overflow.max(0.0);
        let frame = mode::XFrame { spring: st.spring, dt, catch_up, scale, land_wheel };
        let max = st.x.max;
        let stepped = st.x.motion.step(&mut st.x.offset, max, frame);
        if stepped.by_hand { st.moved(); }
        if let Some(source) = stepped.source { st.note_source(source); }
        let moving = stepped.moving;
        let clamped = st.x.offset.clamp(0.0, st.x.max);
        if (clamped - st.x.offset).abs() > 1e-6 {
            st.x.offset = clamped;
            st.note_source(crate::ScrollSource::Programmatic);
        }
        moving
    }
}

impl RuntimeCore {
    /// A wheel or trackpad delta in points on both axes (positive moves content right and
    /// down). The gesture's first delta picks the axis and the rest of the gesture keeps it:
    /// mostly horizontal scrolls the innermost [`El::scroll_x`] or [`El::scroll_xy`] viewport
    /// under (x, y), anything else the innermost vertical one as [`Self::wheel`] does. Call
    /// [`Self::wheel_began`] and [`Self::wheel_ended`] where the platform reports phases;
    /// without them a pause of 0.1 s ends a gesture. An [`El::on_wheel`] handler under the
    /// pointer hears it first; [`Self::wheel_event`] also passes modifiers and phases.
    pub fn wheel_xy(&mut self, x: f32, y: f32, dx: f32, dy: f32) {
        if dx == 0.0 && dy == 0.0 { return; }
        self.wheel_event(crate::WheelEvent::new(dx, dy).at(x, y));
    }

    /// The gesture the oldest wheel delta still waiting for `on_wheel` handlers belongs to: the
    /// only owner a new gesture can hand over to, since the queue runs in order.
    pub(in crate::runtime) fn wheel_pending(&self) -> Option<Attempt> {
        self.frame.queue.iter().find_map(|a| match a {
            Action::Wheel { gesture, .. } => Some(*gesture),
            Action::WheelRepost(r) => Some(r.gesture),
            _ => None,
        })
    }

    /// Whether a wheel delta waits in the queue for `on_wheel` handlers: one of gesture `of`,
    /// or of any gesture.
    pub(in crate::runtime) fn wheel_queued(&self, of: Option<Attempt>) -> bool {
        self.frame.queue.iter().any(|a| match a {
            Action::Wheel { gesture, .. } => of.is_none_or(|of| *gesture == of),
            Action::WheelRepost(r) => of.is_none_or(|of| r.gesture == of),
            _ => false,
        })
    }

    /// Scrolls by a delta no `on_wheel` handler took, on the axis the gesture locked to.
    /// `phased` is that delta's own gesture's policy, which a delta queued before a newer
    /// gesture began keeps.
    pub(in crate::runtime) fn wheel_scroll_for(&mut self, gesture: Attempt, ev: crate::WheelEvent, phased: bool, start: crate::runtime::gesture_dispatch::WheelStart) {
        let (x, y) = (ev.x, ev.y);
        let (dx, dy) = shift_scroll_delta(ev);
        let synth_trackpad = self.scroll.trackpad_momentum() && phased && ev.precise && !ev.notch && !ev.momentum;
        if synth_trackpad {
            if ev.phase == crate::GesturePhase::Began && matches!(self.scroll.trackpad_state(), scroll_trackpad::State::Idle) {
                self.trackpad_began(self.now_clock());
            }
            if dx != 0.0 || dy != 0.0 {
                if self.reduced_motion || self.settled {
                    self.cancel_trackpad_pan_clamped();
                    self.wheel_scroll_axes(gesture, x, y, ev, phased, start);
                } else {
                    self.scroll.wheel_lock.sync_gesture(gesture);
                    if let Some((horizontal, dx, dy)) = self.wheel_scroll_pick(gesture, ev, phased, true, start) {
                        self.trackpad_pan_delta(gesture, x, y, dx, dy, ev.mods, horizontal, start);
                    }
                }
            }
            if ev.phase == crate::GesturePhase::Ended { if ev.cancelled { self.trackpad_lost(); } else { self.trackpad_ended(self.now_clock()); } }
            return;
        }
        if dx == 0.0 && dy == 0.0 { return; }
        self.wheel_scroll_axes(gesture, x, y, ev, phased, start);
    }

    #[allow(clippy::too_many_arguments)]
    fn wheel_scroll_axes(&mut self, gesture: Attempt, x: f32, y: f32, ev: crate::WheelEvent, phased: bool, start: crate::runtime::gesture_dispatch::WheelStart) {
        self.scroll.wheel_lock.sync_gesture(gesture);
        // Without phases, a delta wholly on the other axis is another wheel turning (Shift let
        // go, a tilt, a second device), so it picks afresh rather than being dropped.
        let Some((horizontal, dx, dy)) = self.wheel_scroll_pick(gesture, ev, phased, false, start) else { return };
        if horizontal {
            if dx != 0.0 { self.wheel_x(gesture, x, y, dx, ev.notch, ev.momentum, phased, start); }
        } else if dy != 0.0 {
            if ev.notch {
                self.wheel_notch(x, y, dy, ev.mods, phased, start)
            } else {
                self.wheel_from(x, y, dy, ev.mods, phased, ev.momentum, start)
            }
        }
    }

    /// An undecided precision gesture retains its opening motion, keyed to its own attempt.
    /// Pure single-axis fractions need no slop. An outward horizontal push at an edge leaves
    /// it undecided and drops that push, so reversing can scroll without lifting the fingers,
    /// unless synthesized trackpad rubber-banding can pull past that edge with no vertical
    /// viewport in the chain to yield to.
    fn wheel_scroll_pick(&mut self, gesture: Attempt, ev: crate::WheelEvent, phased: bool, rubber_band: bool, start: crate::runtime::gesture_dispatch::WheelStart) -> Option<(bool, f32, f32)> {
        let (mut dx, mut dy) = shift_scroll_delta(ev);
        if !phased && let Some((target, mapped_dx)) = self.wheel_x_from_vertical(ev, start) {
            return Some((self.scroll.wheel_lock.repick(gesture, Some(target)), mapped_dx, 0.0));
        }
        if let Some(h) = self.scroll.wheel_lock.keeps_axis(gesture, dx, dy, phased) {
            return Some((h, dx, dy));
        }
        let precise = phased && ev.precise && !ev.notch;
        if precise && let Some(WheelOwner::Unpicked { dx: x, dy: y }) = self.scroll.wheel_lock.owner_of(gesture) {
            dx += x;
            dy += y;
            if (dx == 0.0 && dy == 0.0) || (dx != 0.0 && dy != 0.0 && dx.abs().max(dy.abs()) < 1.0) {
                self.scroll.wheel_lock.set_owner(gesture, WheelOwner::Unpicked { dx, dy });
                return None;
            }
        }
        let across = self.wheel_x_target(ev.x, ev.y, dx, dy, start);
        if precise && dx.abs() > dy.abs() && across.is_none()
            && let Some(edge) = self.scroll_at_axis_from(ev.x, ev.y, true, start)
        {
            if rubber_band && self.scroll_at_axis_from(ev.x, ev.y, false, start).is_none() {
                return Some((self.scroll.wheel_lock.repick(gesture, Some(edge)), dx, dy));
            }
            self.scroll.wheel_lock.set_owner(gesture, WheelOwner::default());
            return None;
        }
        Some((self.scroll.wheel_lock.repick(gesture, across), dx, dy))
    }

    /// The platform began a trackpad gesture (winit's `TouchPhase::Started` on a wheel event):
    /// its first delta picks the axis afresh, unless it is the momentum of one that just ended.
    pub fn wheel_began(&mut self) {
        let now = self.now_clock();
        let gesture = self.scroll.wheel_lock.gesture;
        // A delta queued for `on_wheel` handlers hasn't picked who has the gesture yet.
        let queued = self.wheel_queued(Some(gesture));
        let pending = self.wheel_pending();
        self.scroll.wheel_began_at(now, queued, pending);
        if self.scroll.trackpad_momentum() {
            self.trackpad_began(now);
        }
    }

    /// The platform ended a trackpad gesture normally (`TouchPhase::Ended`).
    pub fn wheel_ended(&mut self) { self.finish_wheel(false); }
    /// The platform cancelled a trackpad gesture (`TouchPhase::Cancelled`): ends without momentum.
    pub(crate) fn wheel_cancelled(&mut self) { self.finish_wheel(true); }
    fn finish_wheel(&mut self, cancelled: bool) {
        let now = self.now_clock();
        self.scroll.wheel_ended_at(now, cancelled);
        self.finish_phased_wheel_snaps();
        if self.scroll.trackpad_momentum() && !self.wheel_queued(None) {
            if cancelled { self.trackpad_lost(); } else { self.trackpad_ended(now); }
        }
    }

    /// The window lost the pointer or focus: a gesture in progress won't report its end here.
    pub(in crate::runtime) fn wheel_lost(&mut self) {
        let pending = self.wheel_pending();
        self.scroll.wheel_lost(pending);
        self.finish_phased_wheel_snaps();
        self.trackpad_lost();
    }

    /// Scrolls the horizontal viewport latched for `gesture` (or the innermost one at (x, y)) by
    /// `dx` points: 1:1, or for whole notches of a wheel eased there as the vertical axis does
    /// (`Self::wheel_notch`).
    #[allow(clippy::too_many_arguments)]
    fn wheel_x(&mut self, gesture: Attempt, x: f32, y: f32, dx: f32, notch: bool, momentum: bool, phased: bool, start: crate::runtime::gesture_dispatch::WheelStart) {
        let latched = match self.scroll.wheel_lock.owner_of(gesture) { Some(WheelOwner::Horizontal(id)) => Some(*id), _ => None }.filter(|id| {
            self.tree.node_index.get(id).is_some_and(|&i| self.is_scroll_viewport(i, true))
        });
        let Some(id) = latched.or_else(|| self.scroll_at_axis_from(x, y, true, start)) else {
            self.release_hover_hold();
            self.dismiss_help_on_scroll();
            return;
        };
        self.interrupt_scroll_coast(Some((id, true)));
        let glides = notch && self.wheel_glides();
        let curve_cfg = self.scroll.wheel_curve();
        let scale = f64::from(self.env.scale * self.zoom());
        let Some(st) = self.scroll.scrolls.get_mut(&id) else {
            self.release_hover_hold();
            self.dismiss_help_on_scroll();
            return;
        };
        let before = st.x.offset;
        if glides {
            let easing = matches!(st.x.motion, XMotion::Wheel(_));
            let mut curve = match st.x.motion { XMotion::Wheel(c) => c, _ => scroll_wheel::WheelEase::still(st.x.offset, curve_cfg) };
            curve.follow(st.x.offset);
            let (base, delta, max) = (curve.target(), st.x.toward(f64::from(dx)), st.x.max);
            let raw_to = (base + delta).clamp(0.0, max);
            let to = self.tree.node_index.get(&id).copied().map_or(raw_to, |vi| self.snap_step_target(vi, true, base, raw_to, max, delta.signum(), delta != 0.0));
            let Some(st) = self.scroll.scrolls.get_mut(&id) else { self.release_hover_hold(); self.dismiss_help_on_scroll(); return; };
            let moved = curve.retarget_with(to, scale, curve_cfg);
            if moved {
                st.x.motion = XMotion::Wheel(curve);
                st.moved();
            } else if easing {
                // Sent back to where it is: it stays put.
                st.x.motion = XMotion::Rest;
            }
            // Release hover hold after entering XMotion::Wheel so layout_moving() is true.
            self.release_hover_hold();
            self.dismiss_help_on_scroll();
            if moved {
                log_event!(self, "wheel-x-notch {dx:.1}");
                self.pointer.scroll_cancels_press(&self.tree, id);
            }
            return;
        }
        let delta = st.x.toward(f64::from(dx));
        st.x.offset = (st.x.offset + delta).clamp(0.0, st.x.max);
        st.x.motion = XMotion::Rest;
        st.moved();
        let moved = st.x.offset != before;
        if moved {
            st.note_source(if momentum { crate::ScrollSource::Momentum } else { crate::ScrollSource::Direct });
        }
        self.note_wheel_direct_snap(id, true, before, delta, phased);
        if !phased { self.release_hover_hold(); }
        self.dismiss_help_on_scroll();
        log_event!(self, "wheel-x {dx:.1}");
        if moved {
            self.pointer.scroll_cancels_press(&self.tree, id);
        }
    }

    /// Releases a scroll with velocity (vx, vy) in points per second (positive moves content
    /// right and down), which the runtime decays, on the axis [`Self::wheel_xy`] would pick
    /// for it. [`Self::fling`] is the vertical one.
    pub fn fling_xy(&mut self, x: f32, y: f32, vx: f32, vy: f32) {
        if vx.abs() <= vy.abs() || self.scroll_at_axis(x, y, true).is_none() {
            self.fling(x, y, vy);
            return;
        }
        self.release_hover_hold();
        self.dismiss_help_on_scroll();
        let Some(id) = self.scroll_at_axis(x, y, true) else { return };
        if let Some(v) = self.scroll.scrolls.get(&id).map(|st| st.x.toward(f64::from(vx)) as f32) {
            if !self.start_snap_fling(id, true, v) && let Some(st) = self.scroll.scrolls.get_mut(&id) { st.x.motion = XMotion::Momentum(v); }
            log_event!(self, "fling-x {vx:.0}");
            if vx != 0.0 { self.pointer.scroll_cancels_press(&self.tree, id); }
        }
    }

    /// How far horizontal viewport `i`'s content reaches past its end edge (its right, or its
    /// left right to left), negative while it fits.
    fn scroll_overflow_x(&self, i: usize) -> f64 {
        let view = self.tree.nodes[i].target;
        let flow = self.tree.nodes[i].flow;
        let s = self.env.scale;
        let mut content_w = self.scroll_children(i)
            .map(|c| {
                let r = self.tree.nodes[c].target;
                f64::from(match flow {
                    crate::el::Flow::Ltr => r[2] - view[0],
                    crate::el::Flow::Rtl => view[2] - r[0],
                })
            })
            .reduce(f64::max)
            .unwrap_or(0.0);
        // Per-line `LineLayout { nowrap: true }` can overflow a fixed-width wrapped text leaf.
        let mut skip_under: Option<usize> = None;
        for j in i + 1..self.tree.nodes.len() {
            let n = &self.tree.nodes[j];
            if n.parent() < Some(i) {
                break;
            }
            if let Some(su) = skip_under {
                if std::iter::successors(n.parent(), |&p| self.tree.nodes[p].parent()).any(|p| p == su) {
                    continue;
                }
                skip_under = None;
            }
            if self.is_exiting(n.id) || !self.scene.contains(n.id) {
                skip_under = Some(j);
                continue;
            }
            if let (Some(spec), Some(laid)) = (n.text_spec(), n.text_layout())
                && spec.cold.has_nowrap_line_layout()
            {
                let inner_w = (n.target[2] - n.target[0] - n.inset[0] - n.inset[2]).max(0.0);
                let full_w = laid.view().full_width() / s;
                let caret_pad = if n.input.is_some() { 2.0 } else { 0.0 };
                match flow {
                    crate::el::Flow::Ltr if full_w > inner_w + 0.5 => {
                        let right = n.target[0] + n.inset[0] + full_w.ceil() + n.inset[2].max(caret_pad);
                        content_w = content_w.max(f64::from(right - view[0]));
                    }
                    crate::el::Flow::Rtl => {
                        if let Some((lo, _)) = laid.view().extent() {
                            let lo_pt = lo / s;
                            if lo_pt < -0.5 {
                                let left = n.target[0] + n.inset[0] + lo_pt.floor() - n.inset[0].max(caret_pad);
                                content_w = content_w.max(f64::from(view[2] - left));
                            }
                        }
                    }
                    _ => {}
                }
            }
            if (n.vis.clip.is_some() && n.vis.clip_axes.x()) || (n.scroll.is_some() && n.scroll_axes.x()) {
                skip_under = Some(j);
            }
        }
        content_w - f64::from(view[2] - view[0])
    }

    /// Steps viewport `i`'s horizontal limit and momentum, as `step_scroll` does the vertical.
    pub(in crate::runtime) fn step_scroll_x(&mut self, i: usize, dt: f32, catch_up: bool) -> bool {
        let id = self.tree.nodes[i].id;
        let overflow = self.scroll_overflow_x(i);
        if let Some(active) = self.step_touch_scroll(id, overflow, dt, true) { return active; }
        let scale = f64::from(self.env.scale * self.zoom());
        let land_wheel = !self.wheel_glides();
        self.scroll.step_x_state(id, overflow, dt, catch_up, scale, land_wheel)
    }

    /// `Tx::scroll_into_view` on x: scrolls the nearest horizontal viewport around row `key`
    /// (within `scope`, when given) just far enough to show it, leaving its `El::scroll_margin`.
    pub(in crate::runtime) fn reveal_row_x(&mut self, app: &mut dyn AppDriver, scope: Option<&str>, key: &str, highlight: Option<&str>, instant: bool) {
        for pass in 0..4 {
            let mut estimated = false;
            let geometry = self.resolve_reveal_target(scope, key, highlight)
                .map(|(i, [x0, _, x1, _], _)| (i, x0, (x1 - x0).max(0.0)))
                .and_then(|(i, target_x, target_w)| {
                    let v = std::iter::successors(self.tree.nodes[i].parent(), |&p| self.tree.nodes[p].parent())
                        .take_while(|&p| in_scope(&self.tree.nodes[p].path, scope))
                        .find(|&p| self.tree.nodes[p].scroll.is_some() && self.tree.nodes[p].scroll_axes.x())?;
                    let view = &self.tree.nodes[v];
                    let start = match view.flow {
                        crate::el::Flow::Ltr => target_x - view.target[0],
                        crate::el::Flow::Rtl => view.target[2] - (target_x + target_w),
                    };
                    Some((v, f64::from(start), f64::from(target_w), f64::from(view.local.w)))
                })
                .or_else(|| {
                    let (list, index) = self.resolve_virtual_row(scope, key)?;
                    if !list.horizontal { return None; }
                    let id = *self.tree.path_ids.get(list.scroll_path.as_str())?;
                    let v = *self.tree.node_index.get(&id)?;
                    estimated = true;
                    let left = f64::from(list.top) + f64::from(list.pad_left) + list.item_offset(index);
                    let width = f64::from(list.item_extent(index));
                    Some((v, left, width, f64::from(list.viewport)))
                });
            let Some((v, left, width, viewport)) = geometry else { return };
            if self.tree.nodes[v].hidden { return; }
            let (margin, id) = (f64::from(self.tree.nodes[v].scroll_edges.margin), self.tree.nodes[v].id);
            let max = self.scroll_overflow_x(v).max(0.0);
            let cur = {
                let Some(st) = self.scroll.scrolls.get_mut(&id) else { return };
                st.x.max = max;
                st.x.offset
            };
            let raw_offset = scroll_edge::reveal(cur, left, width, viewport, margin).clamp(0.0, max);
            let offset = if estimated {
                if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                    st.snap.clear_axis(true);
                }
                raw_offset
            } else if pass > 0 || (raw_offset - cur).abs() > 1e-6 {
                let eff_margin = margin.min(((viewport - width) / 2.0).max(0.0));
                let vis_lo = left + width + eff_margin - viewport;
                let vis_hi = left - eff_margin;
                self.snap_reveal_target(v, true, raw_offset, (vis_lo, vis_hi), max)
            } else {
                cur
            };
            if (offset - cur).abs() < 1e-6 && pass > 0 { return; }
            if let Some(st) = self.scroll.scrolls.get_mut(&id) && offset != st.x.offset {
                st.x.offset = offset;
                st.x.motion = XMotion::Rest;
                st.moved();
                st.note_source(crate::ScrollSource::Programmatic);
            }
            let window = if pass == 0 { self.virtual_window_changed() } else { self.virtual_viewport_uncovered() };
            if !window { return; }
            self.commit_virtual_scroll(app, &Tx { commit: if instant { Commit::Instant } else { Commit::Animate }, ..Tx::default() });
        }
    }
}

#[cfg(test)]
#[path = "x_tests.rs"]
mod tests;
