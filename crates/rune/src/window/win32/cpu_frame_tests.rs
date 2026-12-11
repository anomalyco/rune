use super::{
    BackoffEvent, Blit, FirstCopy, Shown, TIMER_FRAME, settle_flags_for,
    should_lift_held_cloak, should_lift_show_cloak,
};
use crate::window::surface::Backoff;

#[test]
fn failed_present_leaves_shown_uncopied_and_retries_full_copy_next_frame() {
    let rects = [[0, 0, 16, 16]];

    // Unchanged internal-wake frame with no full-blit debt skips present completely.
    let mut skip_called = false;
    let (skipped, skip_failed) =
        Shown::Copied((64, 48)).advance_render((64, 48), false, false, false, &[], |_| {
            skip_called = true;
            true
        });
    assert!(!skip_called);
    assert!(!skip_failed);
    assert_eq!(skipped, Shown::Copied((64, 48)));

    // Successful steady-state present advances to Copied using Blit::Rects with no retry.
    let mut saw_rects = false;
    let (shown, failed) =
        Shown::Copied((64, 48)).advance_render((64, 48), false, false, false, &rects, |blit| {
            saw_rects = matches!(blit, Blit::Rects(r) if r == rects.as_slice());
            true
        });
    assert!(saw_rects);
    assert!(!failed);
    assert_eq!(shown, Shown::Copied((64, 48)));

    // DPI change or lost backing forces Blit::All even when rects are empty and !owed.
    let mut saw_dpi_all = false;
    let (dpi_shown, dpi_failed) =
        Shown::Copied((64, 48)).advance_render((64, 48), false, true, false, &[], |blit| {
            saw_dpi_all = matches!(blit, Blit::All);
            true
        });
    assert!(saw_dpi_all);
    assert!(!dpi_failed);
    assert_eq!(dpi_shown, Shown::Copied((64, 48)));

    let mut saw_backing_all = false;
    let (backing_shown, backing_failed) =
        Shown::Copied((64, 48)).advance_render((64, 48), false, false, true, &[], |blit| {
            saw_backing_all = matches!(blit, Blit::All);
            true
        });
    assert!(saw_backing_all);
    assert!(!backing_failed);
    assert_eq!(backing_shown, Shown::Copied((64, 48)));

    // Failed present must not transition to Copied; it drops to Nothing (uncopied) and flags
    // retry so copy_first does not issue a second BitBlt in the same frame.
    let (failed_shown, present_failed) =
        Shown::Copied((64, 48)).advance_render((64, 48), false, false, false, &rects, |_| false);
    assert!(present_failed);
    assert_eq!(failed_shown, Shown::Nothing);

    // copy_first in the same frame is a no-op on Shown::Nothing (single-BitBlt invariant).
    let mut same_frame_called = false;
    let (after_same_frame, outcome) = failed_shown.advance_first((64, 48), || {
        same_frame_called = true;
        true
    });
    assert!(!same_frame_called);
    assert_eq!(outcome, FirstCopy::Skipped);
    assert_eq!(after_same_frame, Shown::Nothing);

    // Next frame promotes Nothing -> Waiting without blitting in advance_render, then
    // copy_first retries Blit::All; if that fails it stays Waiting and flags retry, and once
    // it succeeds it transitions to Copied.
    let mut next_render_called = false;
    let (waiting, waiting_failed) =
        after_same_frame.advance_render((64, 48), false, false, false, &rects, |_| {
            next_render_called = true;
            true
        });
    assert!(!next_render_called);
    assert!(!waiting_failed);
    assert_eq!(waiting, Shown::Waiting);

    let (still_waiting, first_fail) = waiting.advance_first((64, 48), || false);
    assert_eq!(first_fail, FirstCopy::Failed);
    assert_eq!(still_waiting, Shown::Waiting);

    let (recovered, first_ok) = still_waiting.advance_first((64, 48), || true);
    assert_eq!(first_ok, FirstCopy::Copied);
    assert_eq!(recovered, Shown::Copied((64, 48)));

    // Size change or OS-owed repaint uses Blit::All and also flags retry on failure.
    let mut saw_all = false;
    let (resized_fail, resized_present_failed) =
        Shown::Copied((64, 48)).advance_render((80, 48), false, false, false, &rects, |blit| {
            saw_all = matches!(blit, Blit::All);
            false
        });
    assert!(saw_all);
    assert!(resized_present_failed);
    assert_eq!(resized_fail, Shown::Nothing);

    // If normal rendering resumes while a full copy is pending, advance_render uses Blit::All.
    let mut saw_pending_all = false;
    let (resumed, resumed_failed) =
        Shown::PendingFull((64, 48)).advance_render((64, 48), false, false, false, &rects, |blit| {
            saw_pending_all = matches!(blit, Blit::All);
            true
        });
    assert!(saw_pending_all);
    assert!(!resumed_failed);
    assert_eq!(resumed, Shown::Copied((64, 48)));
}

#[test]
fn failed_copy_last_retries_full_present_while_handover_pending() {
    // Non-owed handover tick on Copied skips without calling present.
    let mut idle_called = false;
    let (unchanged, idle_failed) = Shown::Copied((64, 48)).advance_last(false, |_| {
        idle_called = true;
        true
    });
    assert!(!idle_called);
    assert!(!idle_failed);
    assert_eq!(unchanged, Shown::Copied((64, 48)));

    // Owed handover tick that succeeds stays Copied without retry.
    let (last_ok, last_ok_failed) = Shown::Copied((64, 48)).advance_last(true, |size| {
        assert_eq!(size, (64, 48));
        true
    });
    assert!(!last_ok_failed);
    assert_eq!(last_ok, Shown::Copied((64, 48)));

    // Failed copy_last preserves PendingFull (not Nothing) and flags retry so the scheduled
    // retry while handover is still pending actually invokes present again even when !owed.
    let (pending, first_failed) = Shown::Copied((64, 48)).advance_last(true, |_| false);
    assert!(first_failed);
    assert_eq!(pending, Shown::PendingFull((64, 48)));
    assert!(!should_lift_held_cloak(pending));

    let mut retry_calls = 0usize;
    let (still_pending, retry_failed) = pending.advance_last(false, |size| {
        retry_calls += 1;
        assert_eq!(size, (64, 48));
        false
    });
    assert_eq!(retry_calls, 1);
    assert!(retry_failed);
    assert_eq!(still_pending, Shown::PendingFull((64, 48)));

    let (recovered, recover_failed) = still_pending.advance_last(false, |size| {
        retry_calls += 1;
        assert_eq!(size, (64, 48));
        true
    });
    assert_eq!(retry_calls, 2);
    assert!(!recover_failed);
    assert_eq!(recovered, Shown::Copied((64, 48)));

    // Once recovered, non-owed handover ticks and non-copied states skip without calling present.
    let mut skip_called = false;
    for (state, owed) in [
        (recovered, false),
        (Shown::Nothing, true),
        (Shown::Waiting, true),
    ] {
        let (next, failed) = state.advance_last(owed, |_| {
            skip_called = true;
            false
        });
        assert!(!skip_called);
        assert!(!failed);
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
    let (still_waiting, failed_first) = Shown::Waiting.advance_first((64, 48), || false);
    assert_eq!(failed_first, FirstCopy::Failed);
    assert!(!should_lift_show_cloak(failed_first));
    assert!(!should_lift_held_cloak(still_waiting));
    assert_eq!(settle_flags_for(false, true, failed_first == FirstCopy::Failed), (true, false));

    // A skipped first copy (e.g. after advance_render failed on the same frame) must also keep
    // any held cloak in place until a subsequent copy succeeds.
    assert!(!should_lift_show_cloak(FirstCopy::Skipped));
    assert!(!should_lift_held_cloak(Shown::Nothing));

    // Once the retry copy_first succeeds, the reveal cloak may lift and the idle window rests.
    let (copied, ok_first) = still_waiting.advance_first((64, 48), || true);
    assert_eq!(ok_first, FirstCopy::Copied);
    assert!(should_lift_show_cloak(ok_first));
    assert!(should_lift_held_cloak(copied));
    assert_eq!(settle_flags_for(false, true, ok_first == FirstCopy::Failed), (false, true));
}
