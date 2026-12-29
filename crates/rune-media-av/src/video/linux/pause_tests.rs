use super::super::Kind;
use super::state::{
    FirstFrameLatch, should_drop_queued_frame_on_pause, should_finish_preroll_on_async_done,
    should_keep_live_video_frame,
};

#[test]
fn pause_drops_queued_frame_only_when_idle_and_unheld() {
    // Plain pause discards an unconsumed frame that would otherwise jump forward later.
    assert!(should_drop_queued_frame_on_pause(false, false, false, false));
    // Active seek, queued paused seek/step, held initial `pts == 0` frame, and EOS stay intact.
    assert!(!should_drop_queued_frame_on_pause(true, false, false, false));
    assert!(!should_drop_queued_frame_on_pause(false, true, false, false));
    assert!(!should_drop_queued_frame_on_pause(false, false, true, false));
    assert!(!should_drop_queued_frame_on_pause(false, false, false, true));

    for seeking in [false, true] {
        for has_pending_seek in [false, true] {
            for holding_first_frame in [false, true] {
                for eos in [false, true] {
                    let expected = !seeking && !has_pending_seek && !holding_first_frame && !eos;
                    assert_eq!(
                        should_drop_queued_frame_on_pause(
                            seeking,
                            has_pending_seek,
                            holding_first_frame,
                            eos,
                        ),
                        expected,
                        "seeking={seeking} has_pending_seek={has_pending_seek} holding={holding_first_frame} eos={eos}",
                    );
                }
            }
        }
    }
}

#[test]
fn pause_respects_first_frame_latch_until_cleared() {
    let now = rune_core::time::now();
    let mut latch = FirstFrameLatch::new(Kind::Video);
    assert!(should_drop_queued_frame_on_pause(false, false, latch.is_holding(), false));

    assert!(latch.on_frame_queued(now));
    assert!(latch.is_holding());
    assert!(!should_drop_queued_frame_on_pause(false, false, latch.is_holding(), false));

    // Non-zero seek clears the hold; clearing on park also allows dropping queued frames.
    latch.clear();
    assert!(!latch.is_holding());
    assert!(should_drop_queued_frame_on_pause(false, false, latch.is_holding(), false));
}

#[test]
fn async_done_finishes_preroll_only_when_expected() {
    // Spurious `AsyncDone` while ready and steady (e.g. `Playing -> Paused`) must not re-preroll.
    assert!(!should_finish_preroll_on_async_done(true, false, false, false));
    // Initial preroll, unpark preroll, paused seek/step, and dmabuf downgrade renegotiation do.
    assert!(should_finish_preroll_on_async_done(false, false, false, false));
    assert!(should_finish_preroll_on_async_done(true, true, false, false));
    assert!(should_finish_preroll_on_async_done(true, false, true, false));
    assert!(should_finish_preroll_on_async_done(true, false, false, true));

    for ready in [false, true] {
        for prerolling_unpark in [false, true] {
            for seeking in [false, true] {
                for awaiting_cpu_replacement in [false, true] {
                    let expected =
                        !ready || prerolling_unpark || seeking || awaiting_cpu_replacement;
                    assert_eq!(
                        should_finish_preroll_on_async_done(
                            ready,
                            prerolling_unpark,
                            seeking,
                            awaiting_cpu_replacement,
                        ),
                        expected,
                        "ready={ready} unpark={prerolling_unpark} seeking={seeking} awaiting={awaiting_cpu_replacement}",
                    );
                }
            }
        }
    }
}

#[test]
fn live_video_frame_kept_only_when_playing_or_seeking() {
    // Late sample arriving after pause with no seek is discarded so the paused frame stays put.
    assert!(!should_keep_live_video_frame(false, false, false));
    // Playing samples and paused seek/step completions stay queued.
    assert!(should_keep_live_video_frame(true, false, false));
    assert!(should_keep_live_video_frame(false, true, false));
    assert!(should_keep_live_video_frame(false, false, true));

    for want_playing in [false, true] {
        for seek_cleared in [false, true] {
            for seeking in [false, true] {
                let expected = want_playing || seek_cleared || seeking;
                assert_eq!(
                    should_keep_live_video_frame(want_playing, seek_cleared, seeking),
                    expected,
                    "want_playing={want_playing} seek_cleared={seek_cleared} seeking={seeking}",
                );
            }
        }
    }
}

#[test]
fn pull_wake_restores_dropped_undrawn_frame_only_when_paused_and_idle() {
    use super::lifecycle::{PullWake, decide_pull_wake};

    // Paused video parked after dropping an undrawn frame requests a single restore seek.
    let (mut parked_undrawn, mut suppressed) = (true, false);
    assert_eq!(
        decide_pull_wake(&mut parked_undrawn, &mut suppressed, false, true, false, false, false),
        PullWake::RestoreParkedFrame,
    );
    assert!(!parked_undrawn, "parked_undrawn must be consumed on first pull");
    assert_eq!(
        decide_pull_wake(&mut parked_undrawn, &mut suppressed, false, true, false, false, false),
        PullWake::None,
    );

    // Muted video parked while undrawn and later paused clears undrawn_suppressed and restores.
    let (mut parked_undrawn, mut suppressed) = (true, true);
    assert_eq!(
        decide_pull_wake(&mut parked_undrawn, &mut suppressed, true, true, false, false, false),
        PullWake::RestoreParkedFrame,
    );
    assert!(!parked_undrawn);
    assert!(!suppressed);

    // Playing parked video wakes normally without enqueueing a redundant restore seek.
    let (mut parked_undrawn, mut suppressed) = (true, true);
    assert_eq!(
        decide_pull_wake(&mut parked_undrawn, &mut suppressed, true, true, true, false, false),
        PullWake::Wake,
    );
    assert!(!parked_undrawn);
    assert!(!suppressed);

    // An existing pending seek or terminal error consumes parked_undrawn without overwriting it.
    let (mut parked_undrawn, mut suppressed) = (true, false);
    assert_eq!(
        decide_pull_wake(&mut parked_undrawn, &mut suppressed, false, true, false, true, false),
        PullWake::None,
    );
    assert!(!parked_undrawn);

    let (mut parked_undrawn, mut suppressed) = (true, false);
    assert_eq!(
        decide_pull_wake(&mut parked_undrawn, &mut suppressed, false, true, false, false, true),
        PullWake::None,
    );
    assert!(!parked_undrawn);

    // Paused parked video whose frame was already drawn stays asleep.
    let (mut parked_undrawn, mut suppressed) = (false, false);
    assert_eq!(
        decide_pull_wake(&mut parked_undrawn, &mut suppressed, false, true, false, false, false),
        PullWake::None,
    );
}
