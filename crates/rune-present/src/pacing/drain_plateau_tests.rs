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

fn push_120_with(
    drain: &mut PresentDrain,
    t0: Instant,
    seq: &mut u64,
    cpu: Duration,
    lag: Option<Duration>,
    interval: Option<Duration>,
) {
    let target = t0 + PERIOD_120 * (*seq as u32);
    drain.record_submitted_with_interval(*seq, target, cpu, PERIOD_120, interval);
    drain.record_presented(*seq, lag.map(|l| target + l), PERIOD_120);
    *seq += 1;
}

fn push_120(drain: &mut PresentDrain, t0: Instant, seq: &mut u64, lag: Duration) {
    push_120_with(drain, t0, seq, Duration::from_millis(1), Some(lag), None);
}

fn tick_120(drain: &mut PresentDrain, t0: Instant, seq: u64, interactive: bool) -> TickDecision {
    let last = t0 + PERIOD_120 * (seq as u32 - 1);
    drain.on_tick_opportunity_with_input(
        Some(last),
        last + PERIOD_120,
        PERIOD_120,
        false,
        false,
        interactive,
    )
}

fn setup_120_floor(drain: &mut PresentDrain, t0: Instant, seq: &mut u64) {
    push_120(drain, t0, seq, PERIOD_120);
    push_120(drain, t0, seq, PERIOD_120);
    assert_eq!(tick_120(drain, t0, *seq, true), TickDecision::Skip);
    push_120(drain, t0, seq, PERIOD_120);
    assert_eq!(drain.floor(), PERIOD_120);
    assert_eq!(drain.min_seen_lag(), Some(PERIOD_120));
}

fn setup_120_probe_hold_after_deferred(t0: Instant) -> (PresentDrain, u64, Duration) {
    let plateau = PERIOD_120 * 2;
    let mut drain = PresentDrain::new();
    let mut seq = 1u64;
    setup_120_floor(&mut drain, t0, &mut seq);
    push_120(&mut drain, t0, &mut seq, plateau);
    push_120(&mut drain, t0, &mut seq, plateau);
    assert_eq!(tick_120(&mut drain, t0, seq, true), TickDecision::Skip);
    push_120(&mut drain, t0, &mut seq, plateau);
    while !matches!(drain.phase(), DrainPhase::PendingSkip { .. }) {
        push_120(&mut drain, t0, &mut seq, plateau);
    }
    assert_eq!(tick_120(&mut drain, t0, seq, false), TickDecision::Draw);
    assert!(matches!(drain.phase(), DrainPhase::Deferred { .. }));
    assert_eq!(tick_120(&mut drain, t0, seq, true), TickDecision::Draw);
    push_120(&mut drain, t0, &mut seq, plateau);
    push_120(&mut drain, t0, &mut seq, plateau);
    assert_eq!(tick_120(&mut drain, t0, seq, true), TickDecision::Skip);
    push_120(&mut drain, t0, &mut seq, PERIOD_120);
    assert_eq!(drain.failed_plateau(), Some(plateau));
    assert_eq!(drain.diagnostics().drain_probes_improved, 0);
    (drain, seq, plateau)
}

#[test]
fn ephemeral_skip_probe_rebound_counts_unchanged_and_preserves_backoff_and_plateau() {
    let t0 = rune_core::time::now();
    let plateau = PERIOD_120 * 2;
    let mut drain = PresentDrain::new();
    let mut seq = 1u64;
    setup_120_floor(&mut drain, t0, &mut seq);

    // Each interactive skip drops lag to 8.33 ms for 15 frames (< PROBE_HOLD_FRAMES) and then
    // rebounds to 16.67 ms without a CPU overrun. The first rebound performs a tentative backed-off
    // retry without confirming `failed_plateau`; from the second consecutive rebound onward
    // (`PLATEAU_REBOUND_CONFIRM`), `failed_plateau` is confirmed and backoff climbs 4..480.
    let mut observed = Vec::new();
    for step in 0..8u64 {
        while !matches!(drain.phase(), DrainPhase::PendingSkip { .. }) {
            push_120(&mut drain, t0, &mut seq, plateau);
        }
        assert_eq!(tick_120(&mut drain, t0, seq, true), TickDecision::Skip);
        for _ in 0..15 {
            push_120(&mut drain, t0, &mut seq, PERIOD_120);
        }
        assert_eq!(drain.diagnostics().drain_probes_improved, 0);
        push_120(&mut drain, t0, &mut seq, plateau);
        push_120(&mut drain, t0, &mut seq, plateau);
        let expected_plateau = (step + 1 >= u64::from(PLATEAU_REBOUND_CONFIRM)).then_some(plateau);
        assert_eq!(drain.failed_plateau(), expected_plateau);
        assert_eq!(drain.diagnostics().drain_probes_improved, 0);
        assert_eq!(drain.diagnostics().drain_probes_unchanged, step + 2);
        let DrainPhase::Monitoring { cooldown_left, .. } = drain.phase() else {
            panic!("expected Monitoring with backoff, got {:?}", drain.phase());
        };
        observed.push(cooldown_left);
    }
    assert_eq!(observed, vec![4, 8, 16, 32, 60, 120, 240, 480]);

    // Unsteered stream (#9665): first rebound stays tentative and retries once after
    // `INITIAL_COOLDOWN`; second consecutive rebound confirms `failed_plateau` and defers all
    // subsequent probes.
    let mut unsteered = PresentDrain::new();
    let mut useq = 1u64;
    setup_120_floor(&mut unsteered, t0, &mut useq);
    for expected_cd in [INITIAL_COOLDOWN, INITIAL_COOLDOWN * 2] {
        while !matches!(unsteered.phase(), DrainPhase::PendingSkip { .. }) {
            push_120(&mut unsteered, t0, &mut useq, plateau);
        }
        assert_eq!(
            tick_120(&mut unsteered, t0, useq, false),
            TickDecision::Skip
        );
        for _ in 0..15 {
            push_120(&mut unsteered, t0, &mut useq, PERIOD_120);
        }
        push_120(&mut unsteered, t0, &mut useq, plateau);
        push_120(&mut unsteered, t0, &mut useq, plateau);
        assert_eq!(
            unsteered.phase(),
            DrainPhase::Monitoring {
                consecutive_late: 0,
                cooldown_left: expected_cd,
                next_cooldown: expected_cd * 2,
            }
        );
    }
    assert_eq!(unsteered.failed_plateau(), Some(plateau));
    while !matches!(unsteered.phase(), DrainPhase::PendingSkip { .. }) {
        push_120(&mut unsteered, t0, &mut useq, plateau);
    }
    assert_eq!(
        tick_120(&mut unsteered, t0, useq, false),
        TickDecision::Draw
    );
    assert!(matches!(unsteered.phase(), DrainPhase::Deferred { .. }));
    for _ in 0..200 {
        assert_eq!(
            tick_120(&mut unsteered, t0, useq, false),
            TickDecision::Draw
        );
        push_120(&mut unsteered, t0, &mut useq, plateau);
    }

    // Re-probing after waking from `Deferred` retains `failed_plateau` and `MAX_COOLDOWN` when a
    // 17-frame dip to 8.33 ms rebounds to 16.67 ms.
    let (mut resumed, mut rseq, _) = setup_120_probe_hold_after_deferred(t0);
    for _ in 1..17 {
        push_120(&mut resumed, t0, &mut rseq, PERIOD_120);
    }
    assert_eq!(resumed.failed_plateau(), Some(plateau));
    assert_eq!(resumed.diagnostics().drain_probes_improved, 0);
    push_120(&mut resumed, t0, &mut rseq, plateau);
    push_120(&mut resumed, t0, &mut rseq, plateau);
    assert_eq!(resumed.failed_plateau(), Some(plateau));
    assert_eq!(resumed.diagnostics().drain_probes_improved, 0);
    assert_eq!(resumed.diagnostics().drain_probes_unchanged, 3);
    assert_eq!(
        resumed.phase(),
        DrainPhase::Monitoring {
            consecutive_late: 0,
            cooldown_left: MAX_COOLDOWN,
            next_cooldown: MAX_COOLDOWN,
        }
    );
}

#[test]
fn isolated_transient_stalls_at_ticks_30_and_50_recover_at_60_and_120_hz() {
    // Two isolated GPU stalls 20 ticks apart (inside `PROBE_HOLD_FRAMES`) must not leave an
    // unattended animation permanently 1 refresh behind: the first rebound performs a tentative
    // backed-off retry, drains back to depth 0, and clears backoff once steady frames hold.
    for (hz, period) in [(60, PERIOD_60), (120, PERIOD_120)] {
        for lead in [1u64, 2] {
            for latency in [1u32, 2] {
                for extra in [1u64, u64::from(latency)] {
                    let mut sim = SimFifo::new(period, lead, latency);
                    for k in 0..300u64 {
                        let stall = if k == 30 || k == 50 { extra } else { 0 };
                        let _ = sim.step_tick(k, Duration::ZERO, Duration::from_millis(1), stall);
                    }
                    sim.flush(300);
                    assert_eq!(
                        sim.current_queue_depth(299),
                        0,
                        "hz={hz} lead={lead} lat={latency} extra={extra} skips={:?}",
                        sim.skip_ticks
                    );
                    assert_eq!(
                        sim.core.drain().failed_plateau(),
                        None,
                        "hz={hz} lead={lead} lat={latency} extra={extra}"
                    );
                    assert_eq!(sim.core.drain().phase(), DrainPhase::default());
                    assert!(
                        sim.lags[sim.lags.len() - 100..]
                            .iter()
                            .all(|&(_, lag)| lag == STEADY_JITTER),
                        "hz={hz} lead={lead} lat={latency} extra={extra}"
                    );
                }
            }
        }
    }
}

#[test]
fn repeating_fifteen_on_time_two_late_one_on_time_two_late_does_not_defeat_backoff() {
    let t0 = rune_core::time::now();
    let plateau = PERIOD_120 * 2;

    for interactive in [false, true] {
        let mut drain = PresentDrain::new();
        let mut seq = 1u64;
        setup_120_floor(&mut drain, t0, &mut seq);
        let mut skips = 0u64;
        let cycles = if interactive { 400 } else { 200 };

        for _ in 0..cycles {
            if tick_120(&mut drain, t0, seq, interactive) == TickDecision::Skip {
                skips += 1;
                for _ in 0..15 {
                    push_120(&mut drain, t0, &mut seq, PERIOD_120);
                }
                push_120(&mut drain, t0, &mut seq, plateau);
                push_120(&mut drain, t0, &mut seq, plateau);
            } else {
                push_120(&mut drain, t0, &mut seq, PERIOD_120);
                push_120(&mut drain, t0, &mut seq, plateau);
                push_120(&mut drain, t0, &mut seq, plateau);
            }
        }

        assert_eq!(drain.failed_plateau(), Some(plateau));
        assert_eq!(drain.diagnostics().drain_probes_improved, 0);
        if interactive {
            assert!(
                skips <= 10,
                "interactive repeating flicker must back off (got {skips} skips)"
            );
            assert!(matches!(
                drain.phase(),
                DrainPhase::Monitoring {
                    next_cooldown: MAX_COOLDOWN,
                    ..
                }
            ));
        } else {
            assert_eq!(skips, u64::from(PLATEAU_REBOUND_CONFIRM));
            assert!(matches!(drain.phase(), DrainPhase::Deferred { .. }));
        }
    }

    // Literal flat repeating `(15 on-time, 2 late, 1 on-time, 2 late)` cadence without gating on
    // `Skip` likewise retains `failed_plateau` and defers once unsteered.
    let mut flat = PresentDrain::new();
    let mut fseq = 1u64;
    setup_120_floor(&mut flat, t0, &mut fseq);
    let mut flat_skips = 0u64;
    for _ in 0..60 {
        for _ in 0..15 {
            if tick_120(&mut flat, t0, fseq, false) == TickDecision::Skip {
                flat_skips += 1;
            }
            push_120(&mut flat, t0, &mut fseq, PERIOD_120);
        }
        for _ in 0..2 {
            if tick_120(&mut flat, t0, fseq, false) == TickDecision::Skip {
                flat_skips += 1;
            }
            push_120(&mut flat, t0, &mut fseq, plateau);
        }
        if tick_120(&mut flat, t0, fseq, false) == TickDecision::Skip {
            flat_skips += 1;
        }
        push_120(&mut flat, t0, &mut fseq, PERIOD_120);
        for _ in 0..2 {
            if tick_120(&mut flat, t0, fseq, false) == TickDecision::Skip {
                flat_skips += 1;
            }
            push_120(&mut flat, t0, &mut fseq, plateau);
        }
    }
    assert_eq!(flat_skips, u64::from(PLATEAU_REBOUND_CONFIRM));
    assert_eq!(flat.failed_plateau(), Some(plateau));
    assert!(matches!(flat.phase(), DrainPhase::Deferred { .. }));
}

#[test]
fn skip_probe_hold_confirms_improvement_only_after_consecutive_on_time_frames() {
    let t0 = rune_core::time::now();
    let (mut drain, mut seq, plateau) = setup_120_probe_hold_after_deferred(t0);
    let unchanged_before = drain.diagnostics().drain_probes_unchanged;

    // 1 post-skip frame already ran; 28 more reach `PROBE_HOLD_FRAMES - 1` without clearing yet.
    for _ in 0..PROBE_HOLD_FRAMES - 2 {
        push_120(&mut drain, t0, &mut seq, PERIOD_120);
    }
    // Transitional ramp ticks are ignored and do not satisfy the hold window.
    push_120_with(
        &mut drain,
        t0,
        &mut seq,
        Duration::from_millis(1),
        Some(PERIOD_120),
        Some(PERIOD_60),
    );
    assert_eq!(drain.diagnostics().drain_probes_improved, 0);
    assert_eq!(drain.failed_plateau(), Some(plateau));

    // A single-frame late blip resets the consecutive hold streak without recording a rebound.
    push_120(&mut drain, t0, &mut seq, plateau);
    assert_eq!(drain.diagnostics().drain_probes_unchanged, unchanged_before);
    assert_eq!(drain.failed_plateau(), Some(plateau));

    for _ in 0..PROBE_HOLD_FRAMES - 1 {
        push_120(&mut drain, t0, &mut seq, PERIOD_120);
    }
    assert_eq!(drain.diagnostics().drain_probes_improved, 0);
    assert_eq!(drain.failed_plateau(), Some(plateau));

    // Completing `PROBE_HOLD_FRAMES` consecutive on-time frames confirms improvement and resets.
    push_120(&mut drain, t0, &mut seq, PERIOD_120);
    assert_eq!(drain.diagnostics().drain_probes_improved, 1);
    assert_eq!(drain.diagnostics().drain_probes_unchanged, unchanged_before);
    assert_eq!(drain.failed_plateau(), None);
    assert_eq!(drain.phase(), DrainPhase::default());
}

#[test]
fn skip_probe_hold_cancels_as_inconclusive_on_overrun_discard_and_gap() {
    let t0 = rune_core::time::now();

    // CPU overrun during hold marks probe inconclusive and preserves `failed_plateau`.
    let (mut overrun, mut oseq, plateau) = setup_120_probe_hold_after_deferred(t0);
    push_120_with(
        &mut overrun,
        t0,
        &mut oseq,
        PERIOD_120,
        Some(PERIOD_120),
        None,
    );
    assert_eq!(overrun.diagnostics().drain_probes_inconclusive, 1);
    assert_eq!(overrun.diagnostics().drain_probes_improved, 0);
    assert_eq!(overrun.failed_plateau(), Some(plateau));

    // Metal discard during hold marks probe inconclusive and preserves `failed_plateau`.
    let (mut discard, mut dseq, _) = setup_120_probe_hold_after_deferred(t0);
    push_120_with(
        &mut discard,
        t0,
        &mut dseq,
        Duration::from_millis(1),
        None,
        None,
    );
    assert_eq!(discard.diagnostics().drain_probes_inconclusive, 1);
    assert_eq!(discard.failed_plateau(), Some(plateau));

    // Natural gap during hold marks probe inconclusive; a delayed pre-gap on-time completion does
    // not advance the clear streak, and clearing requires `PLATEAU_CLEAR_CONFIRM_FRAMES` fresh
    // consecutive post-gap on-time frames.
    let (mut gapped, mut gseq, _) = setup_120_probe_hold_after_deferred(t0);
    let delayed = gseq;
    let delayed_target = t0 + PERIOD_120 * (delayed as u32);
    gapped.record_submitted(
        delayed,
        delayed_target,
        Duration::from_millis(1),
        PERIOD_120,
    );
    gseq += 1;
    gapped.on_gap();
    assert_eq!(gapped.diagnostics().drain_probes_inconclusive, 1);
    assert_eq!(gapped.failed_plateau(), Some(plateau));

    gapped.record_presented(delayed, Some(delayed_target + PERIOD_120), PERIOD_120);
    for _ in 0..PLATEAU_CLEAR_CONFIRM_FRAMES - 1 {
        push_120(&mut gapped, t0, &mut gseq, PERIOD_120);
    }
    assert_eq!(gapped.failed_plateau(), Some(plateau));

    push_120(&mut gapped, t0, &mut gseq, PERIOD_120);
    assert_eq!(gapped.failed_plateau(), None);
    assert_eq!(gapped.phase(), DrainPhase::default());
}

#[test]
fn skip_probe_hold_spike_partial_rebound_and_unconfirmed_floor_behave_cleanly() {
    let t0 = rune_core::time::now();
    let (plateau, spike) = (PERIOD_120 * 2, PERIOD_120 * 3);
    let mut drain = PresentDrain::new();
    let mut seq = 1u64;
    setup_120_floor(&mut drain, t0, &mut seq);

    // First rebound (16.7 -> 8.3 -> 16.7 ms) is tentative; second consecutive rebound into a higher
    // spike (16.7 -> 8.3 -> 25.0 ms) clamps `failed_plateau` to `lag_before` (16.7 ms) while
    // letting subsequent 25.0 ms frames bypass cooldown and drain back to 16.7 ms.
    push_120(&mut drain, t0, &mut seq, plateau);
    push_120(&mut drain, t0, &mut seq, plateau);
    assert_eq!(tick_120(&mut drain, t0, seq, true), TickDecision::Skip);
    for _ in 0..3 {
        push_120(&mut drain, t0, &mut seq, PERIOD_120);
    }
    push_120(&mut drain, t0, &mut seq, plateau);
    push_120(&mut drain, t0, &mut seq, plateau);
    assert_eq!(drain.failed_plateau(), None);

    while !matches!(drain.phase(), DrainPhase::PendingSkip { .. }) {
        push_120(&mut drain, t0, &mut seq, plateau);
    }
    assert_eq!(tick_120(&mut drain, t0, seq, true), TickDecision::Skip);
    for _ in 0..3 {
        push_120(&mut drain, t0, &mut seq, PERIOD_120);
    }
    push_120(&mut drain, t0, &mut seq, spike);
    push_120(&mut drain, t0, &mut seq, spike);
    assert_eq!(drain.failed_plateau(), Some(plateau));
    assert_eq!(drain.diagnostics().drain_probes_unchanged, 3);
    assert_eq!(
        drain.phase(),
        DrainPhase::Monitoring {
            consecutive_late: 0,
            cooldown_left: INITIAL_COOLDOWN * 2,
            next_cooldown: INITIAL_COOLDOWN * 4,
        }
    );
    push_120(&mut drain, t0, &mut seq, spike);
    push_120(&mut drain, t0, &mut seq, spike);
    assert_eq!(tick_120(&mut drain, t0, seq, true), TickDecision::Skip);
    push_120(&mut drain, t0, &mut seq, plateau);
    assert_eq!(drain.diagnostics().drain_probes_improved, 1);

    // Partial rebound after overshoot (25.0 -> 8.3 -> 16.7 ms) counts as improved and settles on
    // the known plateau without arming a plateau-level skip.
    push_120(&mut drain, t0, &mut seq, spike);
    push_120(&mut drain, t0, &mut seq, spike);
    assert_eq!(tick_120(&mut drain, t0, seq, true), TickDecision::Skip);
    for _ in 0..3 {
        push_120(&mut drain, t0, &mut seq, PERIOD_120);
    }
    push_120(&mut drain, t0, &mut seq, plateau);
    push_120(&mut drain, t0, &mut seq, plateau);
    assert_eq!(drain.diagnostics().drain_probes_improved, 2);
    assert_eq!(drain.failed_plateau(), Some(plateau));
    assert_eq!(
        drain.phase(),
        DrainPhase::Monitoring {
            consecutive_late: 0,
            cooldown_left: INITIAL_COOLDOWN * 4,
            next_cooldown: INITIAL_COOLDOWN * 4,
        }
    );

    // Without a confirmed lower baseline at 60 Hz, one brief 2-frame dip and rebound retries
    // tentatively; the second consecutive rebound latches `floor` at 16.7 ms.
    let mut fresh = PresentDrain::new();
    let mut fseq = 1u64;
    for attempt in 0..2 {
        while !matches!(fresh.phase(), DrainPhase::PendingSkip { .. }) {
            push_60(&mut fresh, t0, &mut fseq, PERIOD_60);
        }
        assert_eq!(tick_60(&mut fresh, t0, fseq, true), TickDecision::Skip);
        push_60(&mut fresh, t0, &mut fseq, STEADY_JITTER);
        push_60(&mut fresh, t0, &mut fseq, STEADY_JITTER);
        push_60(&mut fresh, t0, &mut fseq, PERIOD_60);
        push_60(&mut fresh, t0, &mut fseq, PERIOD_60);
        if attempt == 0 {
            assert_eq!(fresh.floor(), Duration::ZERO);
            assert_eq!(fresh.diagnostics().drain_floor_latches, 0);
        }
    }
    assert_eq!(fresh.floor(), PERIOD_60);
    assert_eq!(fresh.diagnostics().drain_floor_latches, 1);
    assert_eq!(fresh.failed_plateau(), None);
    assert_eq!(fresh.phase(), DrainPhase::default());
}
