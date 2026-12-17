use super::{FINISH_LIMIT, NUDGE_EVERY, QUIET_WAIT};
use crate::time::Instant;

/// What a turn does for a hand-over waiting for the frame both renderers draw (`done: None`):
/// fail after `FINISH_LIMIT`, ask for a frame every `NUDGE_EVERY`, or, `paused`, resume
/// `QUIET_WAIT` after the input it paused for stopped, though the window animates on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WaitingTurn { Fail, Resume, Nudge, Wait }

/// `Host::watch_handover` for a hand-over waiting since `since` (paused: since its last input).
/// A paused one never fails: the CPU draws the input, and the GPU isn't late for a frame it
/// wasn't let draw.
#[doc(hidden)] pub fn waiting_turn(now: Instant, since: Instant, nudged: Option<Instant>, paused: bool, input_pending: bool) -> WaitingTurn {
    if paused {
        if !input_pending && now >= since + QUIET_WAIT { return WaitingTurn::Resume; }
    } else if now >= since + FINISH_LIMIT {
        return WaitingTurn::Fail;
    }
    if now < nudged.unwrap_or(since) + NUDGE_EVERY { WaitingTurn::Wait } else { WaitingTurn::Nudge }
}
