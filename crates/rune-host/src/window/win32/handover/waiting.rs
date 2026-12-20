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

/// Whether `Win32CpuFrame::gate` should pause an active DirectComposition hand-over and let the
/// CPU draw immediately instead of blitting the previous frame.
///
/// Pending input always pauses hand-over so typing and scrolling never wait on the GPU. Arrived
/// async font fallbacks pause hand-over whenever an earlier GPU hand-over frame is already in
/// flight (`done_in_flight`), so freshly arrived glyphs are not held behind a stale placeholder
/// frame until that GPU submission completes. When no GPU frame is in flight yet, the CPU frame
/// drains the arrived fallbacks and the GPU draws the same updated frame right away.
#[doc(hidden)] pub const fn should_pause_handover(
    input_pending: bool,
    async_fallbacks_ready: bool,
    done_in_flight: bool,
) -> bool {
    input_pending || (done_in_flight && async_fallbacks_ready)
}

#[cfg(test)]
mod tests {
    use super::should_pause_handover;

    #[test]
    fn handover_pauses_for_input_or_in_flight_async_fallbacks() {
        for (input, fallbacks, done, expected) in [
            (false, false, false, false),
            (false, false, true, false),
            (false, true, false, false),
            (false, true, true, true),
            (true, false, false, true),
            (true, false, true, true),
            (true, true, false, true),
            (true, true, true, true),
        ] {
            assert_eq!(
                should_pause_handover(input, fallbacks, done),
                expected,
                "input={input} fallbacks={fallbacks} done={done}"
            );
        }
    }
}
