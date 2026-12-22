use super::{
    BackoffEvent, Blit, FirstCopy, PresentOutcome, Shown, TIMER_FRAME, can_open_on_cpu,
    note_copy_last_rest,
    settle_flags_for, should_lift_held_cloak, should_lift_show_cloak, win32_cpu_rest_visible,
};
use crate::window::state::rest::{REST_AFTER, SUSTAINED_TRIM_AFTER};
use crate::window::state::{Cover, Life, Rest, Sight};
use crate::window::surface::Backoff;

#[test]
fn failed_present_leaves_shown_uncopied_and_retries_full_copy_next_frame() {
    let rects = [[0, 0, 16, 16]];

    // Unchanged internal-wake frame with no full-blit debt skips present completely without reporting a blit.
    let mut skip_called = false;
    let (skipped, skip_outcome) =
        Shown::Copied((64, 48)).advance_render((64, 48), false, false, false, &[], |_| {
            skip_called = true;
            PresentOutcome::Blitted
        });
    assert!(!skip_called);
    assert_eq!(skip_outcome, PresentOutcome::Empty);
    assert_eq!(skipped, Shown::Copied((64, 48)));

    // Successful steady-state present advances to Copied using Blit::Rects with no retry.
    let mut saw_rects = false;
    let (shown, outcome) =
        Shown::Copied((64, 48)).advance_render((64, 48), false, false, false, &rects, |blit| {
            saw_rects = matches!(blit, Blit::Rects(r) if r == rects.as_slice());
            PresentOutcome::Blitted
        });
    assert!(saw_rects);
    assert_eq!(outcome, PresentOutcome::Blitted);
    assert_eq!(shown, Shown::Copied((64, 48)));

    // Empty-damage steady-state present stays Copied without failing or reporting a blit.
    let (empty_shown, empty_outcome) =
        Shown::Copied((64, 48)).advance_render((64, 48), false, false, false, &rects, |_| {
            PresentOutcome::Empty
        });
    assert_eq!(empty_outcome, PresentOutcome::Empty);
    assert_eq!(empty_shown, Shown::Copied((64, 48)));

    // DPI change or lost backing forces Blit::All even when rects are empty and !owed.
    let mut saw_dpi_all = false;
    let (dpi_shown, dpi_outcome) =
        Shown::Copied((64, 48)).advance_render((64, 48), false, true, false, &[], |blit| {
            saw_dpi_all = matches!(blit, Blit::All);
            PresentOutcome::Blitted
        });
    assert!(saw_dpi_all);
    assert_eq!(dpi_outcome, PresentOutcome::Blitted);
    assert_eq!(dpi_shown, Shown::Copied((64, 48)));

    let mut saw_backing_all = false;
    let (backing_shown, backing_outcome) =
        Shown::Copied((64, 48)).advance_render((64, 48), false, false, true, &[], |blit| {
            saw_backing_all = matches!(blit, Blit::All);
            PresentOutcome::Blitted
        });
    assert!(saw_backing_all);
    assert_eq!(backing_outcome, PresentOutcome::Blitted);
    assert_eq!(backing_shown, Shown::Copied((64, 48)));

    // Failed present must not transition to Copied; it drops to Nothing (uncopied) and flags
    // retry so copy_first does not issue a second BitBlt in the same frame.
    let (failed_shown, failed_outcome) =
        Shown::Copied((64, 48)).advance_render((64, 48), false, false, false, &rects, |_| {
            PresentOutcome::Failed
        });
    assert_eq!(failed_outcome, PresentOutcome::Failed);
    assert_eq!(failed_shown, Shown::Nothing);

    // copy_first in the same frame is a no-op on Shown::Nothing (single-BitBlt invariant).
    let mut same_frame_called = false;
    let (after_same_frame, outcome) = failed_shown.advance_first((64, 48), || {
        same_frame_called = true;
        PresentOutcome::Blitted
    });
    assert!(!same_frame_called);
    assert_eq!(outcome, FirstCopy::Skipped);
    assert_eq!(after_same_frame, Shown::Nothing);

    // Next frame promotes Nothing -> Waiting without blitting in advance_render, then
    // copy_first retries Blit::All; if that fails it stays Waiting and flags retry, and once
    // it succeeds it transitions to Copied.
    let mut next_render_called = false;
    let (waiting, waiting_outcome) =
        after_same_frame.advance_render((64, 48), false, false, false, &rects, |_| {
            next_render_called = true;
            PresentOutcome::Blitted
        });
    assert!(!next_render_called);
    assert_eq!(waiting_outcome, PresentOutcome::Empty);
    assert_eq!(waiting, Shown::Waiting);

    let (still_waiting, first_fail) = waiting.advance_first((64, 48), || PresentOutcome::Failed);
    assert_eq!(first_fail, FirstCopy::Failed);
    assert_eq!(still_waiting, Shown::Waiting);

    let (recovered, first_ok) = still_waiting.advance_first((64, 48), || PresentOutcome::Blitted);
    assert_eq!(first_ok, FirstCopy::Copied);
    assert_eq!(recovered, Shown::Copied((64, 48)));

    // Size change or OS-owed repaint uses Blit::All and also flags retry on failure.
    let mut saw_all = false;
    let (resized_fail, resized_outcome) =
        Shown::Copied((64, 48)).advance_render((80, 48), false, false, false, &rects, |blit| {
            saw_all = matches!(blit, Blit::All);
            PresentOutcome::Failed
        });
    assert!(saw_all);
    assert_eq!(resized_outcome, PresentOutcome::Failed);
    assert_eq!(resized_fail, Shown::Nothing);

    // If normal rendering resumes while a full copy is pending, advance_render uses Blit::All.
    let mut saw_pending_all = false;
    let (resumed, resumed_outcome) =
        Shown::PendingFull((64, 48)).advance_render((64, 48), false, false, false, &rects, |blit| {
            saw_pending_all = matches!(blit, Blit::All);
            PresentOutcome::Blitted
        });
    assert!(saw_pending_all);
    assert_eq!(resumed_outcome, PresentOutcome::Blitted);
    assert_eq!(resumed, Shown::Copied((64, 48)));
}

#[test]
fn failed_copy_last_retries_full_present_while_handover_pending() {
    // Non-owed handover tick on Copied skips without calling present.
    let mut idle_called = false;
    let (unchanged, idle_outcome) = Shown::Copied((64, 48)).advance_last(false, |_| {
        idle_called = true;
        PresentOutcome::Blitted
    });
    assert!(!idle_called);
    assert_eq!(idle_outcome, PresentOutcome::Empty);
    assert_eq!(unchanged, Shown::Copied((64, 48)));

    // Owed handover tick that succeeds stays Copied without retry.
    let (last_ok, last_ok_outcome) = Shown::Copied((64, 48)).advance_last(true, |size| {
        assert_eq!(size, (64, 48));
        PresentOutcome::Blitted
    });
    assert_eq!(last_ok_outcome, PresentOutcome::Blitted);
    assert_eq!(last_ok, Shown::Copied((64, 48)));

    // Failed copy_last preserves PendingFull (not Nothing) and flags retry so the scheduled
    // retry while handover is still pending actually invokes present again even when !owed.
    let (pending, first_outcome) =
        Shown::Copied((64, 48)).advance_last(true, |_| PresentOutcome::Failed);
    assert_eq!(first_outcome, PresentOutcome::Failed);
    assert_eq!(pending, Shown::PendingFull((64, 48)));
    assert!(!should_lift_held_cloak(pending));

    let mut retry_calls = 0usize;
    let (still_pending, retry_outcome) = pending.advance_last(false, |size| {
        retry_calls += 1;
        assert_eq!(size, (64, 48));
        PresentOutcome::Failed
    });
    assert_eq!(retry_calls, 1);
    assert_eq!(retry_outcome, PresentOutcome::Failed);
    assert_eq!(still_pending, Shown::PendingFull((64, 48)));

    let (recovered, recover_outcome) = still_pending.advance_last(false, |size| {
        retry_calls += 1;
        assert_eq!(size, (64, 48));
        PresentOutcome::Blitted
    });
    assert_eq!(retry_calls, 2);
    assert_eq!(recover_outcome, PresentOutcome::Blitted);
    assert_eq!(recovered, Shown::Copied((64, 48)));

    // Once recovered, non-owed handover ticks and non-copied states skip without calling present.
    let mut skip_called = false;
    for (state, owed) in [
        (recovered, false),
        (Shown::Nothing, true),
        (Shown::Waiting, true),
    ] {
        let (next, outcome) = state.advance_last(owed, |_| {
            skip_called = true;
            PresentOutcome::Failed
        });
        assert!(!skip_called);
        assert_eq!(outcome, PresentOutcome::Empty);
        assert_eq!(next, state);
    }
}

#[test]
fn failed_present_schedules_retry_and_holds_reveal_cloak() {
    // An idle visible window settles idle when present succeeds, but a failed present forces
    // moving=true and rests=false so settle invalidates Presented and after_settle arms a
    // retry redraw deadline instead of leaving stale pixels on an idle window.
    assert_eq!(settle_flags_for(false, true, false), (false, true));
    assert_eq!(settle_flags_for(false, true, true), (true, false));

    // Arming the retry backoff deadline wakes the loop to request a redraw.
    let now = crate::time::now();
    let mut backoff = Backoff::default();
    assert_eq!(backoff.deadline(), None);
    drop(backoff.step(BackoffEvent::At(now + TIMER_FRAME)));
    assert_eq!(backoff.deadline(), Some(now + TIMER_FRAME));

    // Failed initial copy_first must keep the reveal cloak held until a retry copy succeeds.
    let (still_waiting, failed_first) =
        Shown::Waiting.advance_first((64, 48), || PresentOutcome::Failed);
    assert_eq!(failed_first, FirstCopy::Failed);
    assert!(!should_lift_show_cloak(failed_first));
    assert!(!should_lift_held_cloak(still_waiting));
    assert_eq!(settle_flags_for(false, true, failed_first == FirstCopy::Failed), (true, false));

    // A skipped first copy (e.g. after advance_render failed on the same frame) must also keep
    // any held cloak in place until a subsequent copy succeeds.
    assert!(!should_lift_show_cloak(FirstCopy::Skipped));
    assert!(!should_lift_held_cloak(Shown::Nothing));

    // Once the retry copy_first succeeds, the reveal cloak may lift and the idle window rests.
    let (copied, ok_first) = still_waiting.advance_first((64, 48), || PresentOutcome::Blitted);
    assert_eq!(ok_first, FirstCopy::Copied);
    assert!(should_lift_show_cloak(ok_first));
    assert!(should_lift_held_cloak(copied));
    assert_eq!(settle_flags_for(false, true, ok_first == FirstCopy::Failed), (false, true));
}

#[test]
fn copy_last_emits_rest_drew_only_on_successful_visible_blit() {
    let mut rest = Rest::default();
    let t0 = crate::time::now();
    let visible = Life::Shown { sight: Sight::Seen };
    let occluded = Life::Shown {
        sight: Sight::Seen.step(Cover::Windows, true),
    };

    // Failed blit, minimized, concealed, cloaked, hidden, or occluded windows never emit `RestEvent::Drew`.
    assert!(!note_copy_last_rest(&mut rest, visible, false, false, false, false, t0, false));
    assert!(!note_copy_last_rest(&mut rest, visible, true, false, false, true, t0, false));
    assert!(!note_copy_last_rest(&mut rest, visible, false, true, false, true, t0, false));
    assert!(!note_copy_last_rest(&mut rest, visible, false, false, true, true, t0, false));
    assert!(!note_copy_last_rest(&mut rest, Life::Hidden { at: 1 }, false, false, false, true, t0, false));
    assert!(!note_copy_last_rest(&mut rest, Life::Unopened, false, false, false, true, t0, false));
    assert!(!note_copy_last_rest(&mut rest, Life::Finished, false, false, false, true, t0, false));
    assert!(!note_copy_last_rest(&mut rest, occluded, false, false, false, true, t0, false));
    assert_eq!(rest, Rest::Rested);

    // Successful visible `copy_last` blit before `Gate::Skip` arms `Rest::Drawing`.
    assert!(note_copy_last_rest(&mut rest, visible, false, false, false, true, t0, false));
    assert_eq!(
        rest,
        Rest::Drawing {
            due: t0 + REST_AFTER,
            soft_due: t0 + SUSTAINED_TRIM_AFTER,
        }
    );
}

#[test]
fn win32_cpu_rest_visible_gates_hidden_minimized_and_occluded() {
    let seen = Life::Shown { sight: Sight::Seen };
    let covered_win = Life::Shown {
        sight: Sight::Seen.step(Cover::Windows, true),
    };
    let covered_sys = Life::Shown {
        sight: Sight::Seen.step(Cover::System, true),
    };

    assert!(win32_cpu_rest_visible(seen, false, false, false, false));
    assert!(!win32_cpu_rest_visible(seen, true, false, false, false));
    assert!(!win32_cpu_rest_visible(seen, false, true, false, false));
    assert!(!win32_cpu_rest_visible(covered_win, false, false, false, false));
    assert!(!win32_cpu_rest_visible(covered_sys, false, false, false, false));
    assert!(!win32_cpu_rest_visible(Life::Hidden { at: 1 }, false, false, false, false));
    assert!(!win32_cpu_rest_visible(Life::Unopened, false, false, false, false));
    assert!(!win32_cpu_rest_visible(Life::Finished, false, false, false, false));
}

#[test]
fn win32_cpu_rest_visible_rejects_concealed_window() {
    let seen = Life::Shown { sight: Sight::Seen };

    assert!(win32_cpu_rest_visible(seen, false, false, false, false));
    assert!(!win32_cpu_rest_visible(seen, false, false, true, false));
}

#[test]
fn win32_cpu_rest_visible_and_copy_last_reject_held_transition_cloak() {
    let seen = Life::Shown { sight: Sight::Seen };
    let mut rest = Rest::default();
    let t0 = crate::time::now();

    // While a fullscreen-transition (or first-frame) DWM cloak is still held, neither a regular
    // CPU frame nor a handover `copy_last` blit counts as visible or emits `RestEvent::Drew`.
    assert!(!win32_cpu_rest_visible(seen, false, false, false, true));
    assert!(!note_copy_last_rest(&mut rest, seen, false, false, true, true, t0, false));
    assert_eq!(rest, Rest::Rested);

    // Once the cloak lifts, a visible `copy_last` blit arms `Rest::Drawing`.
    assert!(win32_cpu_rest_visible(seen, false, false, false, false));
    assert!(note_copy_last_rest(&mut rest, seen, false, false, false, true, t0, false));
    assert_eq!(
        rest,
        Rest::Drawing {
            due: t0 + REST_AFTER,
            soft_due: t0 + SUSTAINED_TRIM_AFTER,
        }
    );
}

#[test]
fn can_open_on_cpu_and_hidden_start_reveal_lifecycle() {
    for cpu_boot in [false, true] {
        for launcher in [false, true] {
            for terminal_gpu_policy in [false, true] {
                assert_eq!(
                    can_open_on_cpu(cpu_boot, launcher, terminal_gpu_policy),
                    cpu_boot && !launcher && !terminal_gpu_policy,
                    "({cpu_boot}, {launcher}, {terminal_gpu_policy})",
                );
            }
        }
    }

    let (waiting, render_out) =
        Shown::Nothing.advance_render((340, 619), false, false, false, &[], |_| {
            panic!("first render before copy_first must not present via advance_render")
        });
    assert_eq!((waiting, render_out), (Shown::Waiting, PresentOutcome::Empty));
    assert!(!should_lift_held_cloak(waiting));

    let (copied, first_out) = waiting.advance_first((340, 619), || PresentOutcome::Blitted);
    assert_eq!((copied, first_out), (Shown::Copied((340, 619)), FirstCopy::Copied));
    assert!(should_lift_held_cloak(copied));
}
