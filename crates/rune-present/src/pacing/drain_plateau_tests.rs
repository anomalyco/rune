use std::time::Duration;

use super::tests::{PERIOD_60, PERIOD_120, STEADY_JITTER, SimFifo};
use super::*;

const PERIOD_240: Duration = Duration::from_nanos(1_000_000_000 / 240);
const FAST_CPU: Duration = Duration::from_micros(500);

fn push_60(drain: &mut PresentDrain, t0: Instant, seq: &mut u64, lag: Duration) {
    let target = t0 + PERIOD_60 * (*seq as u32);
    drain.record_submitted(*seq, target, Duration::from_millis(1), PERIOD_60);
    drain.record_presented(*seq, Some(target + lag), PERIOD_60);
    *seq += 1;
}

fn tick_60(drain: &mut PresentDrain, t0: Instant, seq: u64, interactive: bool) -> TickDecision {
    let last = t0 + PERIOD_60 * (seq as u32 - 1);
    drain.on_tick_opportunity_with_input(
        Some(last),
        last + PERIOD_60,
        PERIOD_60,
        false,
        false,
        interactive,
    )
}

fn run_offset_shift(
    hz: u64,
    period: Duration,
    lead: u64,
    latency: u32,
    early_on_time: usize,
    continuous_input: bool,
) -> SimFifo {
    let mut sim = SimFifo::new(period, lead, latency);
    let mut offset_applied = false;
    for k in 0..40 * hz {
        if continuous_input {
            sim.core.note_input(sim.vsync_time(k));
        }
        let _ = sim.step_tick(k, Duration::ZERO, FAST_CPU, 0);
        if !offset_applied && sim.lags.len() >= early_on_time {
            sim.static_offset = period;
            offset_applied = true;
        }
    }
    sim.flush(40 * hz);
    sim
}

#[test]
fn brief_early_on_time_frames_do_not_prevent_floor_latch() {
    // Models #9318 run 2: 1 or 2 early on-time frames (below `FLOOR_LOWER_CONFIRM_FRAMES`) before
    // a permanent +1 refresh static offset must not pin `min_seen_lag` at ~0 ms. Both unattended
    // and continuously steered streams probe once, latch `floor`, and never skip again.
    for early in [1usize, 2] {
        for continuous_input in [false, true] {
            for (hz, period) in [(60, PERIOD_60), (120, PERIOD_120), (240, PERIOD_240)] {
                for lead in [1u64, 2] {
                    for latency in [1u32, 2] {
                        let sim =
                            run_offset_shift(hz, period, lead, latency, early, continuous_input);
                        assert_eq!(
                            sim.skips, 1,
                            "early={early} input={continuous_input} hz={hz} lead={lead} lat={latency}: {:?}",
                            sim.skip_ticks
                        );
                        assert_eq!(sim.core.drain().floor(), period + STEADY_JITTER);
                        assert_eq!(sim.core.drain().diagnostics().drain_floor_latches, 1);
                    }
                }
            }
        }
    }
}

#[test]
fn gap_breaks_steady_window_so_split_low_lag_frames_do_not_pin_min_seen_lag() {
    let t0 = rune_core::time::now();
    let mut drain = PresentDrain::new();
    let mut seq = 1u64;

    // Two on-time frames separated by a gap from a third on-time frame must not confirm 0.1 ms.
    push_60(&mut drain, t0, &mut seq, STEADY_JITTER);
    push_60(&mut drain, t0, &mut seq, STEADY_JITTER);
    drain.on_gap();
    push_60(&mut drain, t0, &mut seq, STEADY_JITTER);
    assert_eq!(drain.min_seen_lag(), None);

    // Subsequent constant +1 refresh offset probes once and latches `floor`.
    let offset = PERIOD_60 + STEADY_JITTER;
    push_60(&mut drain, t0, &mut seq, offset);
    push_60(&mut drain, t0, &mut seq, offset);
    assert_eq!(tick_60(&mut drain, t0, seq, false), TickDecision::Skip);
    push_60(&mut drain, t0, &mut seq, offset);
    assert_eq!(drain.floor(), offset);
    assert_eq!(drain.diagnostics().drain_floor_latches, 1);
}

#[test]
fn unsteered_animation_defers_same_plateau_retries_and_resumes_on_input_or_spike() {
    // After a confirmed healthy baseline (`FLOOR_LOWER_CONFIRM_FRAMES` on-time frames), a
    // non-drainable +1 refresh offset stays distinct from `floor`: unattended animation skips once
    // and pauses retries (`Deferred`) rather than hitching every `MAX_COOLDOWN` frames.
    for (hz, period) in [(60, PERIOD_60), (120, PERIOD_120), (240, PERIOD_240)] {
        for lead in [1u64, 2] {
            for latency in [1u32, 2] {
                let mut sim = SimFifo::new(period, lead, latency);
                let mut offset_applied = false;
                let mut drew_at_input = false;
                let swap_tick = 20 * hz;
                let input_tick = 21 * hz;
                for k in 0..40 * hz {
                    if k == swap_tick + lead {
                        sim.static_offset = Duration::ZERO;
                    }
                    if k == input_tick {
                        assert_eq!(sim.skips, 1, "hz={hz} lead={lead} lat={latency}");
                        assert_eq!(sim.core.drain().floor(), Duration::ZERO);
                        assert!(matches!(
                            sim.core.drain().phase(),
                            DrainPhase::Deferred { .. }
                        ));
                        sim.core.note_input(sim.vsync_time(k));
                    }
                    let extra = u64::from(k == swap_tick);
                    let drew = sim.step_tick(k, Duration::ZERO, FAST_CPU, extra);
                    if k == input_tick {
                        drew_at_input = drew;
                    }
                    if !offset_applied && sim.lags.len() >= usize::from(FLOOR_LOWER_CONFIRM_FRAMES)
                    {
                        sim.static_offset = period;
                        offset_applied = true;
                    }
                }
                sim.flush(40 * hz);
                assert!(drew_at_input, "first interactive tick must draw (hz={hz})");
                assert_eq!(
                    sim.skips, 2,
                    "expected 1 initial probe + 1 post-input drain (hz={hz} lead={lead} lat={latency}): {:?}",
                    sim.skip_ticks
                );
                assert_eq!(sim.current_queue_depth(40 * hz - 1), 0);
                assert_eq!(sim.core.drain().failed_plateau(), None);
            }
        }
    }

    // While `Deferred` on a 16.67 ms plateau, an unsteered +1 refresh spike (33.33 ms) still
    // drains back to the plateau immediately without waiting for input.
    let mut sim = SimFifo::new(PERIOD_60, 2, 2);
    let mut offset_applied = false;
    for k in 0..600u64 {
        let extra = u64::from(k == 300);
        let _ = sim.step_tick(k, Duration::ZERO, FAST_CPU, extra);
        if !offset_applied && sim.lags.len() >= usize::from(FLOOR_LOWER_CONFIRM_FRAMES) {
            sim.static_offset = PERIOD_60;
            offset_applied = true;
        }
    }
    sim.flush(600);
    assert_eq!(
        sim.skips, 2,
        "expected 1 plateau probe + 1 spike drain: {:?}",
        sim.skip_ticks
    );
    assert_eq!(sim.current_queue_depth(599), 0);
    assert!(matches!(
        sim.core.drain().phase(),
        DrainPhase::Deferred { .. }
    ));
}

#[test]
fn interactive_resume_on_persistent_plateau_caps_next_cooldown_and_ignores_stale_batch() {
    let t0 = rune_core::time::now();
    let mut drain = PresentDrain::new();
    let mut seq = 1u64;

    for _ in 0..FLOOR_LOWER_CONFIRM_FRAMES {
        push_60(&mut drain, t0, &mut seq, STEADY_JITTER);
    }
    // Fail initial probe at +1 refresh, then defer the next unsteered retry.
    push_60(&mut drain, t0, &mut seq, PERIOD_60);
    push_60(&mut drain, t0, &mut seq, PERIOD_60);
    assert_eq!(tick_60(&mut drain, t0, seq, false), TickDecision::Skip);
    push_60(&mut drain, t0, &mut seq, PERIOD_60);
    while !matches!(drain.phase(), DrainPhase::PendingSkip { .. }) {
        push_60(&mut drain, t0, &mut seq, PERIOD_60);
    }
    assert_eq!(tick_60(&mut drain, t0, seq, false), TickDecision::Draw);
    assert!(matches!(drain.phase(), DrainPhase::Deferred { .. }));

    // A batch of late completions arriving before the first interactive tick cannot re-arm a skip
    // onto that tick; the tick draws and enters `Monitoring` with `next_cooldown = MAX_COOLDOWN`.
    push_60(&mut drain, t0, &mut seq, PERIOD_60);
    push_60(&mut drain, t0, &mut seq, PERIOD_60);
    assert_eq!(tick_60(&mut drain, t0, seq, true), TickDecision::Draw);
    assert_eq!(
        drain.phase(),
        DrainPhase::Monitoring {
            consecutive_late: 0,
            cooldown_left: 0,
            next_cooldown: MAX_COOLDOWN,
        }
    );

    // Next failed interactive probe backs off directly to `MAX_COOLDOWN`.
    push_60(&mut drain, t0, &mut seq, PERIOD_60);
    push_60(&mut drain, t0, &mut seq, PERIOD_60);
    assert_eq!(tick_60(&mut drain, t0, seq, true), TickDecision::Skip);
    push_60(&mut drain, t0, &mut seq, PERIOD_60);
    assert_eq!(
        drain.phase(),
        DrainPhase::Monitoring {
            consecutive_late: 0,
            cooldown_left: MAX_COOLDOWN,
            next_cooldown: MAX_COOLDOWN,
        }
    );
}

#[test]
fn delayed_pre_gap_completion_cannot_repopulate_steady_window() {
    let t0 = rune_core::time::now();
    let mut drain = PresentDrain::new();
    let mut seq = 1u64;

    // Submit two pre-gap frames; complete one now and leave `delayed` in flight across `on_gap`.
    push_60(&mut drain, t0, &mut seq, STEADY_JITTER);
    let delayed = seq;
    let delayed_target = t0 + PERIOD_60 * (delayed as u32);
    drain.record_submitted(delayed, delayed_target, Duration::from_millis(1), PERIOD_60);
    seq += 1;
    drain.on_gap();

    // 1 delayed pre-gap completion + 2 post-gap completions must not confirm `min_seen_lag`.
    drain.record_presented(delayed, Some(delayed_target + STEADY_JITTER), PERIOD_60);
    push_60(&mut drain, t0, &mut seq, STEADY_JITTER);
    push_60(&mut drain, t0, &mut seq, STEADY_JITTER);
    assert_eq!(drain.min_seen_lag(), None);

    // Same invariant across a natural gap signaled on `on_tick_opportunity_with_input`.
    let delayed2 = seq;
    let delayed2_target = t0 + PERIOD_60 * (delayed2 as u32);
    drain.record_submitted(
        delayed2,
        delayed2_target,
        Duration::from_millis(1),
        PERIOD_60,
    );
    seq += 1;
    let last = t0 + PERIOD_60 * (seq as u32 - 1);
    assert_eq!(
        drain.on_tick_opportunity_with_input(
            Some(last),
            last + PERIOD_60,
            PERIOD_60,
            true,
            false,
            false,
        ),
        TickDecision::Draw
    );
    drain.record_presented(delayed2, Some(delayed2_target + STEADY_JITTER), PERIOD_60);
    push_60(&mut drain, t0, &mut seq, STEADY_JITTER);
    push_60(&mut drain, t0, &mut seq, STEADY_JITTER);
    assert_eq!(drain.min_seen_lag(), None);

    // A third consecutive post-gap completion confirms `min_seen_lag`.
    push_60(&mut drain, t0, &mut seq, STEADY_JITTER);
    assert_eq!(drain.min_seen_lag(), Some(STEADY_JITTER));
}

#[test]
fn deferred_ignores_stale_above_plateau_completions_before_first_interactive_tick() {
    let t0 = rune_core::time::now();
    let mut drain = PresentDrain::new();
    let mut seq = 1u64;
    let spike = PERIOD_60 * 3;

    for _ in 0..FLOOR_LOWER_CONFIRM_FRAMES {
        push_60(&mut drain, t0, &mut seq, STEADY_JITTER);
    }
    push_60(&mut drain, t0, &mut seq, PERIOD_60);
    push_60(&mut drain, t0, &mut seq, PERIOD_60);
    assert_eq!(tick_60(&mut drain, t0, seq, false), TickDecision::Skip);
    push_60(&mut drain, t0, &mut seq, PERIOD_60);
    while !matches!(drain.phase(), DrainPhase::PendingSkip { .. }) {
        push_60(&mut drain, t0, &mut seq, PERIOD_60);
    }

    // Two frames submitted before entering `Deferred` stay in flight until after deferral.
    let pre1 = seq;
    let pre1_target = t0 + PERIOD_60 * (pre1 as u32);
    drain.record_submitted(pre1, pre1_target, Duration::from_millis(1), PERIOD_60);
    seq += 1;
    let pre2 = seq;
    let pre2_target = t0 + PERIOD_60 * (pre2 as u32);
    drain.record_submitted(pre2, pre2_target, Duration::from_millis(1), PERIOD_60);
    seq += 1;

    assert_eq!(tick_60(&mut drain, t0, seq, false), TickDecision::Draw);
    assert!(matches!(drain.phase(), DrainPhase::Deferred { .. }));

    // Completing those pre-deferral frames above the plateau must keep `Deferred` intact even
    // across a subsequent unsteered tick.
    drain.record_presented(pre1, Some(pre1_target + spike), PERIOD_60);
    drain.record_presented(pre2, Some(pre2_target + spike), PERIOD_60);
    assert!(matches!(drain.phase(), DrainPhase::Deferred { .. }));
    assert_eq!(tick_60(&mut drain, t0, seq, false), TickDecision::Draw);
    assert!(matches!(drain.phase(), DrainPhase::Deferred { .. }));

    // Two back-to-back above-plateau completions arriving before the first interactive tick must
    // not promote `Deferred` into `PendingSkip`; the first interactive tick still draws.
    push_60(&mut drain, t0, &mut seq, spike);
    push_60(&mut drain, t0, &mut seq, spike);
    assert!(matches!(drain.phase(), DrainPhase::Deferred { .. }));
    assert_eq!(tick_60(&mut drain, t0, seq, true), TickDecision::Draw);
    assert_eq!(
        drain.phase(),
        DrainPhase::Monitoring {
            consecutive_late: 0,
            cooldown_left: 0,
            next_cooldown: MAX_COOLDOWN,
        }
    );
}
