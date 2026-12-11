//! Decide whether a resting, occluded or paced overlay needs another frame.

use crate::machine::Effects;
use crate::overlay::Presence;
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::window::Presented;

/// What a shown overlay's last frame drew while it rests, and whether only a due timer asked
/// for the next. That frame builds before it takes a drawable or starts the display link, and
/// draws nothing when it would draw the same pixels: a poll that wakes on a timer and changes
/// nothing on screen presents nothing.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::overlay) enum Quiet<P = Presented> {
    /// What it presented isn't known: nothing drawn yet, or motion, a compositor or a prewarm
    /// frame drew it, or it was covered or hidden since.
    Unknown,
    /// It rests on `presented`. `timer`: only a due timer asked for the next frame, which is
    /// that frame's alone.
    Rests { presented: P, timer: bool },
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::overlay) enum QuietEvent<P = Presented> {
    /// A due timer asks for a frame; `resting`: nothing else does (idle, nothing dirty).
    TimerDue { resting: bool },
    /// `draw_frame` begins.
    FrameStarts,
    /// A frame presented: it rests on `Some` (recorded into what `slot` took), or its pixels
    /// are no longer known.
    Presented(Option<P>),
    /// Covered or hidden: what it last presented may not be what shows next.
    Forget,
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::overlay) enum QuietEffect {
    /// The frame starting is a resting overlay's timer frame: it builds first, and draws
    /// nothing when it would draw `presented` again.
    TimerFrame,
}

// Not derived: that would put a `P: Default` bound on the impl, which `Quiet<Presented>` doesn't need.
#[allow(clippy::derivable_impls)]
impl<P> Default for Quiet<P> {
    fn default() -> Self { Quiet::Unknown }
}

impl<P> Quiet<P> {
    pub(in crate::overlay) fn step(&mut self, event: QuietEvent<P>) -> Effects<QuietEffect> {
        match (self, event) {
            (Quiet::Rests { timer, .. }, QuietEvent::TimerDue { resting: true }) => *timer = true,
            (_, QuietEvent::TimerDue { .. }) => {}
            (Quiet::Rests { timer, .. }, QuietEvent::FrameStarts) => if std::mem::take(timer) { return Effects::one(QuietEffect::TimerFrame) },
            (Quiet::Unknown, QuietEvent::FrameStarts) => {}
            (this, QuietEvent::Presented(Some(presented))) => *this = Quiet::Rests { presented, timer: false },
            (this, QuietEvent::Presented(None) | QuietEvent::Forget) => *this = Quiet::Unknown,
        }
        Effects::none()
    }

    /// The frame it rests on.
    pub(in crate::overlay) fn presented(&self) -> Option<&P> {
        match self {
            Quiet::Rests { presented, .. } => Some(presented),
            Quiet::Unknown => None,
        }
    }

    /// After a frame presents: it rests on that frame (`record` writes it over the last one's
    /// buffers), or its pixels are no longer known (a prewarm frame, motion, a compositor).
    pub(in crate::overlay) fn presented_frame(&mut self, rests: bool, record: impl FnOnce(&mut Option<P>)) {
        let presented = rests.then(|| {
            let mut slot = match std::mem::take(self) {
                Quiet::Rests { presented, .. } => Some(presented),
                Quiet::Unknown => None,
            };
            record(&mut slot);
            slot
        }).flatten();
        self.step(QuietEvent::Presented(presented));
    }
}

/// What a turn's frame does once the surface can draw, before it takes a drawable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::overlay) enum Turn {
    /// Shown but none of it on screen (macOS): it draws nothing. `recheck`: its retry is due,
    /// or it has none, so a miss runs what the frame would have and waits again.
    Occluded { recheck: bool },
    /// Nothing changed and nothing moves.
    Rest,
    /// Waiting out a missed frame's retry, or the timer pacing unpaced motion.
    BackedOff,
    /// Waiting for a Wayland layer surface's `wl_surface.frame` callback from the last present
    /// before acquiring or presenting again.
    AwaitingFrame,
    /// A frame is due. A timer frame may still find nothing new to present (`Quiet`).
    Draw,
}

/// Whether this event-loop turn has already stepped or missed a frame for this overlay, so
/// `wake_due` + occluded recheck or a paced `DisplayTick` miss + `about_to_wait` never advance
/// the runtime twice in one turn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::overlay) enum TurnFrame {
    #[default]
    Idle,
    /// `wake_due` already stepped the runtime for a due timer this turn.
    WakeStepped,
    /// A frame missed in this turn: wait for the next turn or tick instead of retrying in
    /// `about_to_wait`.
    Missed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::overlay) enum TurnEvent {
    NewEvents,
    WakeStepped,
    FrameMissed,
}

impl TurnFrame {
    pub(in crate::overlay) fn step(&mut self, event: TurnEvent) {
        *self = match (*self, event) {
            (_, TurnEvent::NewEvents) => TurnFrame::Idle,
            (TurnFrame::Idle, TurnEvent::WakeStepped) => TurnFrame::WakeStepped,
            (state, TurnEvent::WakeStepped) => state,
            (_, TurnEvent::FrameMissed) => TurnFrame::Missed,
        };
    }

    pub(in crate::overlay) fn stepped(self) -> bool {
        !matches!(self, TurnFrame::Idle)
    }

    pub(in crate::overlay) fn missed(self) -> bool {
        matches!(self, TurnFrame::Missed)
    }
}

/// What `turn` decides from. `occluded` is the panel's reading this turn (macOS);
/// `awaiting_frame` is an outstanding Wayland layer-shell `wl_surface.frame` callback.
#[derive(Clone, Copy, Debug)]
pub(in crate::overlay) struct Gate {
    pub(in crate::overlay) prewarm: bool,
    pub(in crate::overlay) occluded: bool,
    pub(in crate::overlay) awaiting_frame: bool,
    pub(in crate::overlay) dirty: bool,
    pub(in crate::overlay) idle: bool,
    pub(in crate::overlay) retry: Option<Instant>,
    pub(in crate::overlay) missed_this_turn: bool,
    pub(in crate::overlay) held: bool,
}

/// Until it's uncovered, only the retry (or a due timer, in `wake_due`) steps an occluded
/// overlay, however often other windows turn the loop; input waits for the retry too. While a
/// Wayland layer surface awaits its `wl_surface.frame` callback, draws are skipped until the
/// compositor answers. A prewarm frame draws regardless. `now` is read only where a retry is
/// compared.
pub(in crate::overlay) fn turn(gate: Gate, now: impl Fn() -> Instant) -> Turn {
    if !gate.prewarm && gate.missed_this_turn {
        return Turn::BackedOff;
    }
    if !gate.prewarm && gate.occluded {
        return Turn::Occluded { recheck: gate.retry.is_none_or(|retry| retry <= now()) };
    }
    if !gate.prewarm && gate.held { return Turn::Rest; }
    if !gate.dirty && gate.idle { return Turn::Rest; }
    if !gate.prewarm && gate.awaiting_frame { return Turn::AwaitingFrame; }
    if !gate.prewarm && gate.retry.is_some_and(|retry| retry > now()) { return Turn::BackedOff; }
    Turn::Draw
}

/// Which backoff event, if any, an unoccluded reading emits given the overlay's prior
/// `Presence` and whether this loop turn already recorded a missed frame.
///
/// Only a real shown covered-to-visible transition clears a pending occlusion retry (or pulls it
/// to an immediate next-turn wake when the miss occurred in the same loop turn). A fading-out
/// uncover keeps `BackoffEvent::Revealed` (preserving any pending deadline while resetting the
/// next occluded wait). Duplicate visible reads and hidden states leave active backoff untouched.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(in crate::overlay) fn uncover_backoff(
    prior: Presence,
    missed_this_turn: bool,
    now: Instant,
) -> Option<crate::window::BackoffEvent> {
    match prior {
        Presence::Shown { occluded: true } => Some(
            crate::window::BackoffEvent::OverlayUncovered {
                immediate_wake: missed_this_turn.then_some(now),
            },
        ),
        Presence::FadingOut { occluded: true, .. } => {
            Some(crate::window::BackoffEvent::Revealed)
        }
        Presence::Shown { occluded: false }
        | Presence::FadingOut { occluded: false, .. }
        | Presence::Hidden { .. } => None,
    }
}

/// Whether a Wayland layer surface must wait for its outstanding `wl_surface.frame` callback.
/// Once the GPU device is lost, nothing was committed so the callback will never arrive and the
/// surface must not wait on it.
pub(in crate::overlay) fn is_awaiting_frame(frame_ready: bool, device_lost: bool) -> bool {
    !frame_ready && !device_lost
}

/// Whether a non-macOS overlay asks the event loop to keep polling after presenting a frame.
/// A layer surface awaiting its `wl_surface.frame` callback wakes through its watch thread rather
/// than `ControlFlow::Poll`.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(in crate::overlay) fn wants_more(idle: bool, awaiting_frame: bool) -> bool {
    !idle && !awaiting_frame
}

/// Whether no frame will come on its own to run due timers, updates, or drag ends.
pub(in crate::overlay) fn is_frameless(drawing: bool, occluded: bool, awaiting_frame: bool) -> bool {
    !drawing || occluded || awaiting_frame
}

/// Whether advancing a drawing overlay without pending input handlers only polls instead of
/// rebuilding the view and laying out.
pub(in crate::overlay) fn polls_only_when_drawing(shown: bool, occluded: bool, awaiting_frame: bool) -> bool {
    shown && (occluded || awaiting_frame)
}

/// The runtime timer deadline for an overlay: while awaiting a Wayland layer frame callback,
/// ambient visual loops pause until the compositor paints again while app timers still fire.
pub(in crate::overlay) fn timer_deadline(rt: &RuntimeCore, awaiting_frame: bool) -> Option<Instant> {
    if awaiting_frame {
        crate::window::poll_timer_deadline_core(rt)
    } else {
        crate::window::timer_deadline_core(rt)
    }
}
