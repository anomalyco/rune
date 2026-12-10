use std::time::Duration;

use super::READY_FALLBACK;
use crate::window::state::FirstFrame;
use crate::window::surface::{Backoff, BackoffEvent, OCCLUDED_MAX, TIMEOUT_RETRY};

#[test]
fn launcher_first_frame_holds_reveal_and_hide_cancels_late_completion() {
    let now = crate::time::now();
    let mut frame = FirstFrame::default();
    frame.prepare(now);
    assert!(!frame.request_reveal(false, false, now));
    assert!(!frame.ready());
    assert!(frame.complete());
    assert!(frame.ready() && frame.deadline().is_none());
    assert!(!frame.complete(), "a second callback must not reopen a hidden panel");
    let mut canceled = FirstFrame::default();
    canceled.prepare(now);
    assert!(!canceled.request_reveal(false, false, now));
    canceled.hide();
    assert!(!canceled.complete(), "hide before readiness cancels the pending show");
    assert!(canceled.ready());
    assert!(canceled.request_reveal(false, false, now), "the prepared frame can be revealed without another preparation");
    assert!(canceled.deadline().is_none());
}

#[test]
fn launcher_stale_reveal_waits_for_an_unsettled_hidden_frame() {
    let now = crate::time::now();
    let mut frame = FirstFrame::drawn_notified();
    assert!(!frame.complete());
    assert!(frame.request_reveal(false, false, now), "unchanged state reveals the cached frame at once");
    assert!(!frame.pending() && frame.settles());
    assert!(!frame.request_reveal(true, false, now), "changed state renders hidden first");
    assert!(frame.deadline().is_some() && !frame.settles(), "the refresh keeps its new motion");
    frame.gpu_done(); // The hidden frame's fence completed.
    assert!(frame.pending() && frame.complete());
    assert!(!frame.pending() && frame.settles());
    assert!(!frame.request_reveal(true, false, now));
    frame.hide();
    assert!(frame.settles(), "a canceled refresh is an ordinary hidden frame");
    assert!(frame.ready() && frame.deadline().is_none(), "hide stops the refresh retries");
    assert!(!frame.pending() && !frame.complete(), "a late frame does not reveal");

    assert!(!frame.request_reveal(true, false, now));
    assert!(frame.expire(), "a refresh with no drawable reveals the cached frame");
    assert!(frame.ready() && !frame.pending() && frame.deadline().is_none());
    let mut first = FirstFrame::default();
    first.prepare(now);
    assert!(!first.request_reveal(true, false, now));
    assert!(!first.expire() && !first.ready(), "the first frame stays hidden and reports instead");
    first.gpu_done();
    assert!(first.pending() && first.complete(), "a late first frame still reveals");
}

#[test]
fn launcher_refresh_with_no_drawable_retries_and_never_reveals_stale_pixels() {
    let now = crate::time::now();
    let mut frame = FirstFrame::drawn_notified();
    let mut backoff = Backoff::default();
    let missed = |frame: &mut FirstFrame, backoff: &mut Backoff| {
        frame.missed();
        backoff.step(BackoffEvent::HiddenMissed { preparing: frame.deadline().is_some(), now });
        backoff.deadline()
    };
    assert_eq!(missed(&mut frame, &mut backoff), Some(now + TIMEOUT_RETRY), "a hidden refresh that got no drawable tries again");
    assert!(!frame.ready(), "its cached frame no longer counts as ready");
    assert_eq!(missed(&mut frame, &mut backoff), Some(now + TIMEOUT_RETRY * 2), "and backs off");
    for _ in 0..10 { missed(&mut frame, &mut backoff); }
    assert_eq!(backoff.deadline(), Some(now + OCCLUDED_MAX), "up to a re-check every two seconds");
    assert!(!frame.request_reveal(false, false, now), "a reveal waits for the refresh even with nothing new to commit");
    assert!(frame.deadline().is_some());
    assert_eq!(missed(&mut frame, &mut backoff), None, "the first-frame deadline owns its retries");

    // One already on screen shows at once and redraws, rather than retrying a first frame.
    let mut shown = FirstFrame::drawn_notified();
    assert!(shown.request_reveal(true, true, now));
    assert!(shown.deadline().is_none() && shown.ready());
}

#[test]
fn launcher_hidden_resize_holds_reveal_until_the_resized_frame_draws() {
    let now = crate::time::now();
    let mut frame = FirstFrame::drawn_notified();
    assert!(!frame.request_reveal(true, false, now), "changed state refreshes hidden first");
    let deadline = frame.deadline();
    assert!(deadline.is_some());
    frame.gpu_done(); // Hidden refresh drew at the old height and queued a fit_content_height resize.
    assert!(frame.pending());
    frame.missed(); // The hidden surface resized, invalidating the old-height cached pixels.
    assert!(!frame.pending() && !frame.ready() && frame.revealing(), "reveal waits for the resized draw");
    assert_eq!(frame.deadline(), deadline, "keeps the original reveal deadline");
    frame.gpu_done(); // Hidden frame drew at the new height.
    assert!(frame.pending() && frame.complete(), "reveals once the new-height frame finishes");
}

/// `on_ready` starts an app's live work, so it can't wait on a drawable: a window launched
/// covered, occluded or hidden by the system may not draw for as long as it stays that way.
/// It runs at the first frame skipped for being off screen, or `READY_FALLBACK` after opening
/// when no frame comes at all; a window on screen still runs it after its first frame.
#[test]
fn on_ready_runs_for_a_window_launched_occluded_or_hidden() {
    let now = crate::time::now();
    let ms = Duration::from_millis;
    let mut shown = FirstFrame::opened(now);
    assert!(!shown.ready_due(now + ms(16)), "a window on screen waits for its first frame");
    shown.gpu_done();
    assert!(shown.pending() && !shown.complete());
    assert!(shown.take_ready(), "its first frame runs on_ready");
    assert!(!shown.take_ready() && shown.ready_deadline().is_none(), "once");

    let mut covered = FirstFrame::opened(now);
    covered.skipped(now + ms(30));
    assert!(covered.ready_due(now + ms(30)) && covered.take_ready(), "the first covered frame runs on_ready");
    assert!(!covered.ready() && !covered.pending(), "the window isn't ready until it draws");
    covered.skipped(now + ms(60));
    assert_eq!(covered.ready_deadline(), None, "and skipping again doesn't run it again");
    covered.gpu_done(); // Uncovered.
    assert!(covered.pending() && !covered.complete() && !covered.take_ready(), "drawing at last doesn't either");

    let mut hidden = FirstFrame::opened(now);
    assert_eq!(hidden.ready_deadline(), Some(now + READY_FALLBACK), "the event loop wakes for it");
    assert!(!hidden.ready_due(now + READY_FALLBACK - ms(1)));
    assert!(hidden.ready_due(now + READY_FALLBACK) && hidden.take_ready(), "a window that never draws runs it after the fallback");
}
