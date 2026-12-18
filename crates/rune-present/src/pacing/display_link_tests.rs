use std::time::Duration;

use super::*;

const PERIOD_60: Duration = Duration::from_nanos(1_000_000_000 / 60); // 16.666_666 ms
const PERIOD_120: Duration = Duration::from_nanos(1_000_000_000 / 120); // 8.333_333 ms

/// Seeds a core with one paced tick targeting `target` (observed at `seen`), presents `1 ms`
/// after `seen`, and optionally stops it.
fn seeded_core(
    period: Duration,
    fixed_refresh: bool,
    seen: Instant,
    target: Instant,
    stop: bool,
) -> DisplayLinkCore {
    let mut core = DisplayLinkCore::new(period);
    core.set_fixed_refresh(fixed_refresh);
    let _ = core.start();
    assert_eq!(core.claim(Some(target), seen), Opportunity::Tick(target));
    core.presented(seen + Duration::from_millis(1));
    if stop {
        let _ = core.stop();
        let _ = core.start();
    }
    core
}

#[test]
fn fixed_refresh_defers_rested_wake_near_anchored_vsync_after_stop() {
    let origin = rune_core::time::now();
    let seen = origin + Duration::from_millis(10);
    let t0 = seen + Duration::from_millis(13);
    let mut core = seeded_core(PERIOD_60, true, seen, t0, true);

    // 78 periods later (~1.3 s rest): waking 1.45 ms before the projected vsync defers to Wait
    // with `None` skip reason so the already-started display link draws on the next tick.
    let vsync = t0 + PERIOD_60 * 78;
    let wake = vsync - Duration::from_micros(1_450);
    assert_eq!(
        core.claim_with_skip(None, false, wake),
        (Opportunity::Wait, None)
    );

    // The first subsequent tick targeting `vsync + P` is admitted cleanly.
    let next_target = vsync + PERIOD_60;
    assert_eq!(
        core.claim(Some(next_target), vsync + Duration::from_millis(3)),
        Opportunity::Tick(next_target)
    );

    // A stale tick rejected on a rested wake inside the guard preserves `Some(reason)`.
    let mut stale_core = seeded_core(PERIOD_60, true, seen, t0, true);
    let stale_target = vsync - PERIOD_60;
    assert_eq!(
        stale_core.claim_with_skip(Some(stale_target), true, wake),
        (Opportunity::Wait, Some(PacingSkip::Stale))
    );
}

#[test]
fn fixed_refresh_defers_when_anchor_is_ahead_of_now_and_preserves_reason() {
    let origin = rune_core::time::now();
    let mut core = DisplayLinkCore::new(PERIOD_60);
    core.set_fixed_refresh(true);
    let _ = core.start();
    // Claim an unpaced frame without `presented()` so `last_target = origin` and `last_present`
    // stays `None` (so `rested` holds as soon as `now >= origin`).
    assert_eq!(
        core.claim_with_skip(None, false, origin),
        (Opportunity::Now, None)
    );

    // `target` is 7 ms after `origin` (< 12.5 ms min_gap -> `Err(TargetGap)`), so `claim_with_skip`
    // records `vsync_anchor = Some((target, wake))` with `anchor > wake` and 2 ms lead (< P/4).
    let wake = origin + Duration::from_millis(5);
    let near_target = wake + Duration::from_millis(2);
    assert_eq!(
        core.claim_with_skip(Some(near_target), false, wake),
        (Opportunity::Wait, Some(PacingSkip::TargetGap))
    );

    // With 5 ms lead (>= P/4), still `Err(TargetGap)` (11 ms < 12.5 ms), but outside the guard.
    let wake_far = origin + Duration::from_millis(6);
    let far_target = wake_far + Duration::from_millis(5);
    assert_eq!(
        core.claim_with_skip(Some(far_target), false, wake_far),
        (Opportunity::Now, None)
    );

    // Multi-period future anchor projects `anchor + k * period > now` strictly ahead of `now`.
    core.vsync_anchor = Some((wake + PERIOD_60 + Duration::from_millis(2), wake));
    assert!(core.near_vsync(wake));
    core.vsync_anchor = Some((wake + PERIOD_60, wake));
    assert!(!core.near_vsync(wake));
    core.vsync_anchor = Some((wake, wake));
    assert!(!core.near_vsync(wake));
}

#[test]
fn rested_wake_guard_boundary_at_quarter_period_for_60hz_and_120hz() {
    let origin = rune_core::time::now();
    for period in [PERIOD_60, PERIOD_120] {
        let seen = origin + Duration::from_millis(10);
        let t0 = seen + period - Duration::from_millis(3);
        let vsync = t0 + period * 78;

        // Exactly `period / 4` before vsync still claims `Now`.
        let mut at_boundary = seeded_core(period, true, seen, t0, true);
        assert_eq!(
            at_boundary.claim(None, vsync - period / 4),
            Opportunity::Now
        );

        // `1 µs` closer than `period / 4` defers to `Wait`.
        let mut inside = seeded_core(period, true, seen, t0, true);
        assert_eq!(
            inside.claim(None, vsync - period / 4 + Duration::from_micros(1)),
            Opportunity::Wait
        );
    }
}

#[test]
fn unanchored_core_and_urgent_rested_wake_claim_now() {
    let origin = rune_core::time::now();
    let mut fresh = DisplayLinkCore::new(PERIOD_60);
    fresh.set_fixed_refresh(true);
    let _ = fresh.start();
    assert_eq!(fresh.claim(None, origin), Opportunity::Now);

    // Urgent admission bypasses the guard and stays `Opportunity::Now`, consuming the flag.
    let seen = origin + Duration::from_millis(10);
    let t0 = seen + Duration::from_millis(13);
    let vsync = t0 + PERIOD_60 * 78;
    let wake = vsync - Duration::from_micros(1_450);
    let mut core = seeded_core(PERIOD_60, true, seen, t0, true);
    core.admit_once();
    assert!(core.is_urgent());
    assert_eq!(core.claim(None, wake), Opportunity::Now);
    assert!(!core.is_urgent(), "urgent flag must be consumed by claim");
}

#[test]
fn variable_refresh_clears_anchor_on_stop_coast_immediate_and_expired_coast() {
    let origin = rune_core::time::now();
    let seen = origin + Duration::from_millis(10);
    let t0 = seen + Duration::from_millis(13);
    let vsync = t0 + PERIOD_60 * 78;
    let wake = vsync - Duration::from_micros(1_450);

    // Default (`fixed_refresh == false`): `stop()` clears the anchor.
    let mut after_stop = seeded_core(PERIOD_60, false, seen, t0, true);
    assert_eq!(after_stop.claim(None, wake), Opportunity::Now);

    // `coast_immediate()` clears the anchor on variable-refresh screens.
    let mut after_coast_imm = seeded_core(PERIOD_60, false, seen, t0, false);
    let _ = after_coast_imm.coast_immediate();
    let _ = after_coast_imm.start();
    assert_eq!(after_coast_imm.claim(None, wake), Opportunity::Now);

    // Expired `Coasting -> Stopped` clears the anchor on variable-refresh screens.
    let mut after_expired = seeded_core(PERIOD_60, false, seen, t0, false);
    let _ = after_expired.coast();
    let _ = after_expired.stop_if_expired(true);
    assert_eq!(after_expired.state(), LinkState::Stopped);
    let _ = after_expired.start();
    assert_eq!(after_expired.claim(None, wake), Opportunity::Now);

    // Fixed-refresh preserves the anchor across `coast_immediate()`.
    let mut fixed_coast_imm = seeded_core(PERIOD_60, true, seen, t0, false);
    let _ = fixed_coast_imm.coast_immediate();
    let _ = fixed_coast_imm.start();
    assert_eq!(fixed_coast_imm.claim(None, wake), Opportunity::Wait);

    // Variable-refresh with no stop (link still ticking) still guards rested wakes.
    let mut active_vrr = seeded_core(PERIOD_60, false, seen, t0, false);
    assert_eq!(active_vrr.claim(None, wake), Opportunity::Wait);

    // Switching from fixed-refresh to variable-refresh while stopped drops the retained anchor.
    let mut switched = seeded_core(PERIOD_60, true, seen, t0, false);
    let _ = switched.stop();
    switched.set_fixed_refresh(false);
    let _ = switched.start();
    assert_eq!(switched.claim(None, wake), Opportunity::Now);
}

#[test]
fn fixed_refresh_anchor_expires_strictly_past_ten_seconds() {
    let origin = rune_core::time::now();
    let period = Duration::from_millis(20); // 50 Hz: `period / 4 = 5 ms`
    let seen = origin + Duration::from_millis(10);
    // `target + 500 * 20 ms = seen + 10 s + 2 ms`, so `seen + 10 s` sits 2 ms (< 5 ms) before vsync.
    let target = seen + Duration::from_millis(2);

    let mut at_limit = seeded_core(period, true, seen, target, true);
    assert_eq!(
        at_limit.claim(None, seen + Duration::from_secs(10)),
        Opportunity::Wait
    );

    let mut past_limit = seeded_core(period, true, seen, target, true);
    assert_eq!(
        past_limit.claim(
            None,
            seen + Duration::from_secs(10) + Duration::from_nanos(1)
        ),
        Opportunity::Now
    );
}

#[test]
fn anchor_clears_on_period_change_over_1ms_and_reset_display_drain() {
    let origin = rune_core::time::now();
    let seen = origin + Duration::from_millis(10);
    let t0 = seen + Duration::from_millis(13);
    let vsync = t0 + PERIOD_60 * 10;
    let wake = vsync - Duration::from_micros(1_450);

    // `<= 1 ms` jitter (e.g. 60 Hz vs 59.94 Hz) retains the anchor.
    let mut small_shift = seeded_core(PERIOD_60, true, seen, t0, true);
    small_shift.set_period(Duration::from_nanos(16_683_333));
    assert!(small_shift.vsync_anchor.is_some());

    // `> 1 ms` change clears the anchor.
    let mut large_shift = seeded_core(PERIOD_60, true, seen, t0, true);
    large_shift.set_period(PERIOD_60 + Duration::from_micros(1_001));
    assert_eq!(large_shift.vsync_anchor, None);
    assert_eq!(large_shift.claim(None, wake), Opportunity::Now);

    // `reset_display_drain()` clears the anchor.
    let mut reset = seeded_core(PERIOD_60, true, seen, t0, true);
    reset.reset_display_drain();
    assert_eq!(reset.vsync_anchor, None);
    assert_eq!(reset.claim(None, wake), Opportunity::Now);
}

#[test]
fn unclaim_restores_previous_vsync_anchor() {
    let origin = rune_core::time::now();
    let seen = origin + Duration::from_millis(10);
    let t0 = seen + Duration::from_millis(13);

    // Unclaiming the very first tick restores `vsync_anchor` to `None`.
    let mut core = DisplayLinkCore::new(PERIOD_60);
    core.set_fixed_refresh(true);
    let _ = core.start();
    let (opp, rb) = core.claim_with_rollback(Some(t0), seen);
    assert_eq!(opp, Opportunity::Tick(t0));
    assert_eq!(core.vsync_anchor, Some((t0, seen)));
    core.unclaim(rb);
    assert_eq!(core.vsync_anchor, None);
    let wake = t0 + PERIOD_60 * 10 - Duration::from_micros(1_450);
    assert_eq!(core.claim(None, wake), Opportunity::Now);

    // Unclaiming a later shifted tick restores the prior anchor so its phase stays intact.
    let mut shifted = seeded_core(PERIOD_60, true, seen, t0, false);
    let seen2 = seen + PERIOD_60 * 2;
    let t1 = t0 + PERIOD_60 * 2 + PERIOD_60 / 2;
    let (opp2, rb2) = shifted.claim_with_rollback(Some(t1), seen2);
    assert_eq!(opp2, Opportunity::Tick(t1));
    assert_eq!(shifted.vsync_anchor, Some((t1, seen2)));
    shifted.unclaim(rb2);
    assert_eq!(shifted.vsync_anchor, Some((t0, seen)));
    let _ = shifted.stop();
    let _ = shifted.start();
    assert_eq!(shifted.claim(None, wake), Opportunity::Wait);
}
