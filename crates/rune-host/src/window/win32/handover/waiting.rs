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
    font_redraw_pending: bool,
    done_in_flight: bool,
) -> bool {
    input_pending || (done_in_flight && (async_fallbacks_ready || font_redraw_pending))
}

/// Whether pending input or an undrawn async font fallback keeps hand-over paused.
#[doc(hidden)] pub const fn handover_work_pending(
    input_pending: bool,
    async_fallbacks_ready: bool,
    font_redraw_pending: bool,
) -> bool {
    input_pending || async_fallbacks_ready || font_redraw_pending
}

/// Preserves a font relayout drained by `turn.rs` before the next `Win32CpuFrame::gate`.
#[doc(hidden)] pub fn note_turn_fonts_changed(
    font_redraw_pending: &mut bool,
    fonts_changed: bool,
    handing_over: bool,
) {
    if fonts_changed && handing_over {
        *font_redraw_pending = true;
    }
}

/// Clears `font_redraw_pending` once a full runtime step (not an animation-only loop step) ran.
#[doc(hidden)] pub fn clear_font_redraw_after_step(
    font_redraw_pending: &mut bool,
    ran_loop_step: bool,
) {
    if !ran_loop_step {
        *font_redraw_pending = false;
    }
}

/// Whether `Win32CpuFrame::after_submit` may unpause a hand-over paused for input or fonts.
#[doc(hidden)] pub const fn should_unpause_handover(
    animating: bool,
    input_pending: bool,
    async_fallbacks_ready: bool,
    font_redraw_pending: bool,
) -> bool {
    !animating && !handover_work_pending(input_pending, async_fallbacks_ready, font_redraw_pending)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handover_pauses_for_input_or_in_flight_async_fallbacks() {
        for (input, ready, pending, done, expected) in [
            (false, false, false, false, false),
            (false, false, false, true, false),
            (false, true, false, false, false),
            (false, true, false, true, true),
            (false, false, true, false, false),
            (false, false, true, true, true),
            (true, false, false, false, true),
            (true, false, false, true, true),
        ] {
            assert_eq!(should_pause_handover(input, ready, pending, done), expected);
        }
    }

    #[test]
    fn handover_gate_handles_both_arrival_and_turn_predrain_orders() {
        // Order A: fallback arrives and gate runs before turn.rs drains.
        let (mut ready, mut pending, mut done) = (true, false, true);
        assert!(should_pause_handover(false, ready, pending, done));
        done = false;
        // Full CPU step drains inbox and clears pending; after_submit unpauses.
        ready = false;
        clear_font_redraw_after_step(&mut pending, false);
        assert!(!pending && !done);
        assert!(should_unpause_handover(false, false, ready, pending));

        // Order B: turn.rs drains first (clearing ready), then gate runs with done still in flight.
        let (mut ready, mut pending, mut done) = (true, false, true);
        assert!(ready);
        ready = false;
        note_turn_fonts_changed(&mut pending, true, true);
        assert!(pending);
        assert!(should_pause_handover(false, ready, pending, done));
        done = false;
        // Loop-only step must NOT clear pending; full step does.
        clear_font_redraw_after_step(&mut pending, true);
        assert!(pending && handover_work_pending(false, ready, pending));
        assert!(!should_unpause_handover(false, false, ready, pending));
        clear_font_redraw_after_step(&mut pending, false);
        assert!(!pending && !done);
        assert!(should_unpause_handover(false, false, ready, pending));

        // Order C: a second fallback arriving mid-frame keeps handover paused.
        ready = true;
        assert!(!should_unpause_handover(false, false, ready, pending));
        assert!(handover_work_pending(false, ready, pending));

        // Empty drain or non-handover state leaves pending false.
        let mut idle_pending = false;
        note_turn_fonts_changed(&mut idle_pending, false, true);
        note_turn_fonts_changed(&mut idle_pending, true, false);
        assert!(!idle_pending);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn frame_presented_for_blocks_text_complete_without_end_runtime_frame() {
        let _marks = crate::marks::test_scope();
        let has_mark = |name: &str| crate::marks::marks().iter().any(|(n, _)| *n == name);
        crate::window::frame_presented_for(true);
        assert!(has_mark("frame.first.presented"));
        assert!(!has_mark("text.complete"));
        crate::window::frame_presented_for(false);
        assert!(has_mark("text.complete"));
    }
}
