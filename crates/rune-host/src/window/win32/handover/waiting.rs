use super::{FINISH_LIMIT, NUDGE_EVERY, QUIET_WAIT};
use crate::time::Instant;

/// What a turn does for a hand-over waiting for the frame both renderers draw (`done: None`):
/// fail after `FINISH_LIMIT`, ask for a frame every `NUDGE_EVERY`, or, `paused`, resume
/// `QUIET_WAIT` after the input it paused for stopped, though the window animates on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WaitingTurn { Fail, Resume, Nudge, Wait }

/// `Host::watch_handover` for a hand-over waiting since `since` (paused: since its interruption).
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

/// Whether `Win32CpuFrame::gate` (or `Host::run_immediate_dispatch`) should interrupt an active
/// DirectComposition hand-over and let the CPU draw immediately instead of waiting behind an
/// in-flight GPU submission.
///
/// Pending input and arrived or undrawn async font fallbacks only pause hand-over when a GPU
/// hand-over frame is already in flight (`done_in_flight`), so input and freshly arrived glyphs
/// never wait behind a stale submission. When no GPU frame is in flight yet, the CPU step drains
/// the pending work and the GPU draws that same updated frame right away, preventing continuous
/// input from starving hand-over indefinitely.
#[doc(hidden)] pub const fn should_pause_handover(
    input_pending: bool,
    async_fallbacks_ready: bool,
    font_redraw_pending: bool,
    done_in_flight: bool,
) -> bool {
    done_in_flight
        && handover_work_pending(input_pending, async_fallbacks_ready, font_redraw_pending)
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

/// Whether `Win32CpuFrame::after_submit` may unpause a hand-over paused for interrupted input or
/// font work.
///
/// Ongoing animations (such as smooth scrolling) do not keep hand-over paused: once pending input
/// and font updates have been drawn by the CPU, the GPU mirrors that exact same coherent frame
/// before committing the visual.
#[doc(hidden)] pub const fn should_unpause_handover(
    input_pending: bool,
    async_fallbacks_ready: bool,
    font_redraw_pending: bool,
) -> bool {
    !handover_work_pending(input_pending, async_fallbacks_ready, font_redraw_pending)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handover_pauses_only_when_work_interrupts_in_flight_submission() {
        for input in [false, true] {
            for ready in [false, true] {
                for pending in [false, true] {
                    for done in [false, true] {
                        let expected = done && (input || ready || pending);
                        assert_eq!(
                            should_pause_handover(input, ready, pending, done),
                            expected,
                            "input={input} ready={ready} pending={pending} done={done}",
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn continuous_input_and_animation_do_not_starve_handover() {
        let mut paused = false;
        let mut done_in_flight = false;

        // 1. No GPU frame in flight yet: incoming input must not pause handover before the CPU
        // step drains it, so the GPU draws that same updated frame on this turn.
        if should_pause_handover(true, false, false, done_in_flight) {
            paused = true;
            done_in_flight = false;
        }
        assert!(!paused, "input with no in-flight GPU frame must not pause handover");
        assert!(!done_in_flight);
        // CPU drains input and submits; GPU mirrors the frame even while scroll animation runs.
        if should_unpause_handover(false, false, false) {
            paused = false;
        }
        assert!(!paused);
        done_in_flight = true;

        // 2. Next input arrives while that GPU frame is still in flight (also matching immediate
        // keyboard/pointer dispatch): handover pauses and discards the stale in-flight frame so
        // the CPU draws immediately without blocking.
        assert!(should_pause_handover(true, false, false, done_in_flight));
        paused = true;
        done_in_flight = false;
        assert!(paused && !done_in_flight);

        // 3. Once the CPU frame has drained the input (even with ongoing animation), after_submit
        // unpauses BEFORE gpu_draws_same_frame so the GPU immediately retries the coherent frame.
        if should_unpause_handover(false, false, false) {
            paused = false;
        }
        assert!(!paused);

        // 4. If more input or font work is still pending after the step, handover stays paused.
        assert!(!should_unpause_handover(true, false, false));
        assert!(!should_unpause_handover(false, true, false));
        assert!(!should_unpause_handover(false, false, true));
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
        assert!(should_unpause_handover(false, ready, pending));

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
        assert!(!should_unpause_handover(false, ready, pending));
        clear_font_redraw_after_step(&mut pending, false);
        assert!(!pending && !done);
        assert!(should_unpause_handover(false, ready, pending));

        // Order C: a second fallback arriving mid-frame keeps handover paused.
        ready = true;
        assert!(!should_unpause_handover(false, ready, pending));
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
