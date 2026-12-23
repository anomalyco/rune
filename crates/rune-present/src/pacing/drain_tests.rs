use std::collections::VecDeque;
use std::time::Duration;

use super::*;
use crate::pacing::display_link::{DisplayLinkCore, Opportunity};

const PERIOD_60: Duration = Duration::from_nanos(1_000_000_000 / 60); // 16.666_666 ms
const PERIOD_120: Duration = Duration::from_nanos(1_000_000_000 / 120); // 8.333_333 ms
const STEADY_JITTER: Duration = Duration::from_micros(100); // 0.1 ms matching #4098 report

#[derive(Clone, Copy, Debug)]
struct QueuedDrawable {
    seq: u64,
    target: Instant,
    show_vsync: u64,
}

/// Deterministic model of a display-synced macOS `CAMetalLayer` FIFO + `CVDisplayLink`.
///
/// Each tick `k` fires at `t0 + k * period` targeting vsync `k + lead_refreshes`. Submitted
/// drawables enter an ordered FIFO (`max_queued = frame_latency`) that retires at most one
/// drawable per vsync. Any drawable submitted after a hiccup that pushes it behind its target
/// occupies a later vsync slot, shifting all subsequent back-to-back submissions behind it until
/// a refresh is skipped.
struct SimFifo {
    t0: Instant,
    period: Duration,
    lead_refreshes: u64,
    frame_latency: u32,
    core: DisplayLinkCore,
    next_seq: u64,
    /// Last vsync index already claimed by a drawable in the FIFO.
    last_claimed_vsync: u64,
    fifo: VecDeque<QueuedDrawable>,
    /// Recorded `(seq, lag)` for every completed fast/slow drawable.
    lags: Vec<(u64, Duration)>,
    draws: u64,
    skips: u64,
    skip_ticks: Vec<u64>,
    static_offset: Duration,
}

impl SimFifo {
    fn new(period: Duration, lead_refreshes: u64, frame_latency: u32) -> Self {
        let t0 = rune_core::time::now();
        let mut core = DisplayLinkCore::new(period);
        let _ = core.start();
        Self {
            t0,
            period,
            lead_refreshes,
            frame_latency,
            core,
            next_seq: 1,
            last_claimed_vsync: 0,
            fifo: VecDeque::new(),
            lags: Vec::new(),
            draws: 0,
            skips: 0,
            skip_ticks: Vec::new(),
            static_offset: Duration::ZERO,
        }
    }

    fn vsync_time(&self, idx: u64) -> Instant {
        self.t0 + Duration::from_nanos(self.period.as_nanos() as u64 * idx)
    }

    /// Retires every queued drawable whose vsync index is `<= now_vsync` and feeds its
    /// completion into `DisplayLinkCore::note_presented`.
    fn retire_up_to(&mut self, now_vsync: u64) {
        while let Some(front) = self.fifo.front().copied() {
            if front.show_vsync > now_vsync {
                break;
            }
            let _ = self.fifo.pop_front();
            let shown = self.vsync_time(front.show_vsync) + self.static_offset + STEADY_JITTER;
            let lag = shown.saturating_duration_since(front.target);
            self.lags.push((front.seq, lag));
            self.core.note_presented(front.seq, Some(shown));
        }
    }

    /// Runs one tick `k` with optional `acquire_wait`, `cpu_work`, and extra `extra_queue_depth`
    /// (modeling a stall that pushes the drawable `extra_queue_depth` refreshes past `target`,
    /// capped to `frame_latency`).
    fn step_tick(
        &mut self,
        k: u64,
        acquire_wait: Duration,
        cpu_work: Duration,
        extra_queue_depth: u64,
    ) -> bool {
        self.retire_up_to(k);
        let now = self.vsync_time(k);
        let target_vsync = k + self.lead_refreshes;
        let target = self.vsync_time(target_vsync);
        match self.core.claim(Some(target), now) {
            Opportunity::Tick(claimed_target) => {
                assert_eq!(claimed_target, target);
                let submitted = now + acquire_wait + cpu_work;
                let seq = self.next_seq;
                self.next_seq += 1;

                let earliest = target_vsync + extra_queue_depth;
                let max_vsync = target_vsync + u64::from(self.frame_latency) + extra_queue_depth;
                let show_vsync = earliest.max(self.last_claimed_vsync + 1).min(max_vsync);
                self.last_claimed_vsync = show_vsync;
                self.fifo.push_back(QueuedDrawable {
                    seq,
                    target,
                    show_vsync,
                });

                self.core.presented(submitted);
                self.core.note_submitted(seq, target, cpu_work);
                self.draws += 1;
                true
            }
            Opportunity::Wait => {
                self.skips += 1;
                self.skip_ticks.push(k);
                false
            }
            Opportunity::Now | Opportunity::UrgentNow => {
                self.draws += 1;
                true
            }
        }
    }

    fn current_queue_depth(&self, k: u64) -> u64 {
        let target_vsync = k + self.lead_refreshes;
        self.last_claimed_vsync.saturating_sub(target_vsync)
    }

    fn flush(&mut self, final_vsync: u64) {
        self.retire_up_to(final_vsync + 16);
    }
}

fn median_ms(samples: &[Duration]) -> f64 {
    let mut vals: Vec<f64> = samples.iter().map(|d| d.as_secs_f64() * 1000.0).collect();
    vals.sort_by(f64::total_cmp);
    vals[vals.len() / 2]
}

#[test]
fn steady_state_60hz_and_120hz_never_skip_for_frame_latency_1_and_2() {
    for (period, ticks) in [(PERIOD_60, 600u64), (PERIOD_120, 600u64)] {
        for latency in [1u32, 2] {
            let mut sim = SimFifo::new(period, 2, latency);
            for k in 0..ticks {
                assert!(
                    sim.step_tick(k, Duration::ZERO, Duration::from_millis(1), 0),
                    "steady tick {k} must not skip (period={period:?}, latency={latency})"
                );
            }
            sim.flush(ticks);
            assert_eq!(sim.skips, 0);
            assert_eq!(sim.draws, ticks);
            assert!(sim.lags.iter().all(|&(_, lag)| lag == STEADY_JITTER));
        }
    }
}

#[test]
fn near_budget_14ms_frames_at_60hz_preserve_full_refresh_rate() {
    let mut sim = SimFifo::new(PERIOD_60, 2, 2);
    for k in 0..300u64 {
        assert!(
            sim.step_tick(k, Duration::ZERO, Duration::from_millis(14), 0),
            "14 ms near-budget frame on tick {k} must not drop to 30 Hz"
        );
    }
    sim.flush(300);
    assert_eq!(sim.skips, 0);
    assert_eq!(sim.draws, 300);
}

#[test]
fn single_40ms_slow_frame_drains_back_to_zero_lag_for_frame_latency_1_and_2() {
    // Reproduces #4098: 12 s at 60 Hz (720 ticks), drawing every refresh, with one 40 ms slow
    // frame at 2 s (tick 120) backing up the CAMetalLayer FIFO to full `frame_latency` depth.
    for latency in [1u32, 2] {
        let mut sim = SimFifo::new(PERIOD_60, 2, latency);
        let total_ticks = 720u64;
        for k in 0..total_ticks {
            if k == 120 {
                // Slow 40 ms frame pushes queue depth to `frame_latency` (1 or 2 refreshes behind).
                assert!(sim.step_tick(
                    k,
                    Duration::ZERO,
                    Duration::from_millis(40),
                    u64::from(latency)
                ));
                assert_eq!(sim.current_queue_depth(k), u64::from(latency));
            } else if k == 121 || k == 122 {
                // Main thread was sleeping through ticks 121..122 (2.4 refreshes); resume on tick 123.
                sim.retire_up_to(k);
                // Keep FIFO saturated at `latency` refreshes behind tick 123's target, matching
                // the backed-up WindowServer queue observed on macOS in #4098.
                if k == 122 {
                    sim.last_claimed_vsync = (123 + sim.lead_refreshes) + u64::from(latency) - 1;
                }
            } else {
                let _ = sim.step_tick(k, Duration::ZERO, Duration::from_millis(1), 0);
            }
        }
        sim.flush(total_ticks);

        // Must have skipped exactly `latency` ticks to drain `latency` queued drawables.
        assert_eq!(
            sim.skips,
            u64::from(latency),
            "frame_latency({latency}) must skip exactly {latency} refreshes to drain (skipped at {:?})",
            sim.skip_ticks
        );
        // Never skip two consecutive refreshes back-to-back (smooth recovery).
        for pair in sim.skip_ticks.windows(2) {
            assert!(
                pair[1] - pair[0] > 1,
                "frame_latency({latency}) must not skip consecutive ticks: {:?}",
                sim.skip_ticks
            );
        }
        // Queue depth must be fully drained back to 0 within ~12 ticks of the hiccup.
        assert_eq!(sim.current_queue_depth(total_ticks - 1), 0);

        // Every 100-frame bucket median matches steady-state 0.1 ms (not 16.8 ms or 33.4 ms).
        for (bucket_idx, chunk) in sim.lags.as_chunks::<100>().0.iter().enumerate() {
            let durs: Vec<Duration> = chunk.iter().map(|&(_, d)| d).collect();
            let med = median_ms(&durs);
            assert!(
                med < 0.5,
                "frame_latency({latency}) bucket {bucket_idx} median lag stayed elevated: {med:.2} ms"
            );
        }
        // Final 500 frames all land directly on presents_at (0.1 ms).
        for &(seq, lag) in &sim.lags[sim.lags.len() - 500..] {
            assert_eq!(
                lag, STEADY_JITTER,
                "frame_latency({latency}) seq {seq} must stay locked to presents_at after recovery"
            );
        }
    }
}

#[test]
fn blocking_next_drawable_wait_does_not_mask_queued_lag_as_cpu_overrun() {
    // Even if `nextDrawable()` blocks 12 ms waiting for a full drawable pool, post-acquire CPU
    // work is only 1 ms (< 16.67 ms), so PresentDrain still classifies those frames as fast and
    // drains the backed-up FIFO for both frame_latency(1) and frame_latency(2).
    for latency in [1u32, 2] {
        let mut sim = SimFifo::new(PERIOD_60, 2, latency);
        let mut blocked_frames = 0u64;
        for k in 0..200u64 {
            if k == 40 {
                assert!(sim.step_tick(
                    k,
                    Duration::ZERO,
                    Duration::from_millis(40),
                    u64::from(latency)
                ));
            } else if k == 41 || k == 42 {
                // Main thread sleeps through ticks 41..42 during the 40 ms stall.
                sim.retire_up_to(k);
                if k == 42 {
                    sim.last_claimed_vsync = (43 + sim.lead_refreshes) + u64::from(latency) - 1;
                }
            } else {
                let pre_draw_queued = sim.last_claimed_vsync >= k + sim.lead_refreshes;
                let acquire_wait = if pre_draw_queued {
                    Duration::from_millis(12)
                } else {
                    Duration::ZERO
                };
                if sim.step_tick(k, acquire_wait, Duration::from_millis(1), 0) && pre_draw_queued {
                    blocked_frames += 1;
                }
            }
        }
        sim.flush(200);
        assert!(
            blocked_frames >= 2,
            "latency={latency}: expected blocked fast frames while queued"
        );
        assert_eq!(
            sim.skips,
            u64::from(latency),
            "latency={latency}: skips={:?}",
            sim.skip_ticks
        );
        assert!(
            sim.skip_ticks.iter().all(|&k| k > 42),
            "skips must come from PresentDrain after wakeup: {:?}",
            sim.skip_ticks
        );
        assert_eq!(sim.current_queue_depth(199), 0);
        assert!(
            sim.lags[sim.lags.len() - 100..]
                .iter()
                .all(|&(_, lag)| lag == STEADY_JITTER)
        );
    }
}

#[test]
fn gpu_only_stall_drains_without_any_cpu_overrun() {
    for latency in [1u32, 2] {
        let mut sim = SimFifo::new(PERIOD_60, 2, latency);
        for k in 0..200u64 {
            let extra = if k == 30 { u64::from(latency) } else { 0 };
            let _ = sim.step_tick(k, Duration::ZERO, Duration::from_millis(1), extra);
        }
        sim.flush(200);
        assert_eq!(sim.skips, u64::from(latency), "GPU stall latency={latency}");
        assert_eq!(sim.current_queue_depth(199), 0);
        assert!(
            sim.lags[sim.lags.len() - 100..]
                .iter()
                .all(|&(_, lag)| lag == STEADY_JITTER)
        );
    }
}

#[test]
fn self_healing_single_slow_frame_triggers_zero_extra_skips() {
    let mut drain = PresentDrain::new();
    let t0 = rune_core::time::now();
    // Steady frame 1.
    drain.record_submitted(1, t0 + PERIOD_60, Duration::from_millis(1), PERIOD_60);
    drain.record_presented(1, Some(t0 + PERIOD_60 + STEADY_JITTER), PERIOD_60);
    // Slow 40 ms frame 2 lands 2 refreshes late (`cpu_work >= PERIOD_60`), ignored.
    drain.record_submitted(2, t0 + PERIOD_60 * 2, Duration::from_millis(40), PERIOD_60);
    drain.record_presented(2, Some(t0 + PERIOD_60 * 4), PERIOD_60);
    // Frame 3 recovers on its own.
    drain.record_submitted(3, t0 + PERIOD_60 * 5, Duration::from_millis(1), PERIOD_60);
    drain.record_presented(3, Some(t0 + PERIOD_60 * 5 + STEADY_JITTER), PERIOD_60);
    assert_eq!(drain.phase(), DrainPhase::default());
    assert_eq!(
        drain.on_tick_opportunity(
            Some(t0 + PERIOD_60 * 5),
            t0 + PERIOD_60 * 6,
            PERIOD_60,
            false,
            false
        ),
        TickDecision::Draw
    );
}

#[test]
fn sparse_50fps_native_surface_on_60hz_never_skips_or_overwrites() {
    // 50 fps video (every 20 ms) on a 60 Hz display draws 5 of every 6 refreshes with 1 natural
    // idle refresh every 100 ms. Must skip 0 frames and overwrite 0 video frames.
    let mut sim = SimFifo::new(PERIOD_60, 2, 2);
    let push_interval = Duration::from_millis(20);
    let mut next_push_id = 1u64;
    let mut pending_frame: Option<u64> = None;
    let mut overwritten = 0u64;
    let mut drawn_ids = Vec::new();

    for k in 0..300u64 {
        let tick_at = sim.vsync_time(k);
        while sim.t0 + push_interval * (next_push_id as u32 - 1) <= tick_at && next_push_id <= 250 {
            if pending_frame.replace(next_push_id).is_some() {
                overwritten += 1;
            }
            next_push_id += 1;
        }
        if pending_frame.is_some() {
            if sim.step_tick(k, Duration::ZERO, Duration::from_millis(1), 0)
                && let Some(id) = pending_frame.take()
            {
                drawn_ids.push(id);
            }
        } else {
            // Natural free refresh (1 in 6): retire without drawing, link coasts.
            sim.retire_up_to(k);
            let _ = sim.core.coast();
            let _ = sim.core.start();
        }
    }
    sim.flush(300);

    assert_eq!(
        overwritten, 0,
        "50 fps sparse playback must overwrite zero frames"
    );
    assert_eq!(
        drawn_ids.len(),
        250,
        "all 250 pushed 50 fps frames must draw"
    );
    assert_eq!(
        sim.skips, 0,
        "steady 50 fps sparse playback must trigger zero drain skips"
    );
    assert!(sim.lags.iter().all(|&(_, lag)| lag == STEADY_JITTER));
}

#[test]
fn fifty_fps_video_plus_100ms_timer_filling_free_refresh_recovers_after_hiccup() {
    // Models @gualask's real video player: 50 fps video + 100 ms wake_after fills the 1-in-6 free
    // refresh so all 6 of 6 refreshes draw. After one hiccup, the queue drains back to 0 lag.
    let mut sim = SimFifo::new(PERIOD_60, 2, 2);
    for k in 0..360u64 {
        if k == 60 {
            assert!(sim.step_tick(k, Duration::ZERO, Duration::from_millis(40), 2));
        } else if k == 61 || k == 62 {
            sim.retire_up_to(k);
            if k == 62 {
                sim.last_claimed_vsync = (63 + sim.lead_refreshes) + 1;
            }
        } else {
            let _ = sim.step_tick(k, Duration::ZERO, Duration::from_millis(1), 0);
        }
    }
    sim.flush(360);
    assert_eq!(
        sim.skips, 2,
        "must drain both queued drawables: {:?}",
        sim.skip_ticks
    );
    assert!(
        sim.skip_ticks.iter().all(|&k| k > 62),
        "skips must come from PresentDrain after wakeup: {:?}",
        sim.skip_ticks
    );
    assert_eq!(sim.current_queue_depth(359), 0);
    assert!(
        sim.lags[sim.lags.len() - 250..]
            .iter()
            .all(|&(_, lag)| lag == STEADY_JITTER)
    );
}

#[test]
fn natural_gap_and_rested_credit_pending_skip_without_extra_drop() {
    let t0 = rune_core::time::now();
    let mut drain = PresentDrain::new();
    // Arm PendingSkip via 2 consecutive fast late frames.
    for seq in 1..=2u64 {
        let target = t0 + PERIOD_60 * seq as u32;
        drain.record_submitted(seq, target, Duration::from_millis(1), PERIOD_60);
        drain.record_presented(seq, Some(target + PERIOD_60), PERIOD_60);
    }
    assert!(matches!(drain.phase(), DrainPhase::PendingSkip { .. }));

    // A tick arriving after a natural skipped refresh (2 * period >= 1.75 * period, e.g. 50 fps
    // gap, ambient_fps(30), or Low Power Mode 60 Hz on 120 Hz) draws and enters AwaitingProbe.
    let last_target = t0 + PERIOD_60 * 2;
    let after_gap = last_target + PERIOD_60 * 2;
    assert_eq!(
        drain.on_tick_opportunity(Some(last_target), after_gap, PERIOD_60, false, false),
        TickDecision::Draw
    );
    assert!(matches!(
        drain.phase(),
        DrainPhase::AwaitingProbe { after_seq: 2, .. }
    ));

    // Post-gap frame arrives on time -> back to clean Monitoring.
    drain.record_submitted(3, after_gap, Duration::from_millis(1), PERIOD_60);
    drain.record_presented(3, Some(after_gap + STEADY_JITTER), PERIOD_60);
    assert_eq!(drain.phase(), DrainPhase::default());

    // Same when `was_rested` is true or `on_gap()` fires (`Opportunity::Now`).
    for seq in 4..=5u64 {
        let target = after_gap + PERIOD_60 * (seq - 3) as u32;
        drain.record_submitted(seq, target, Duration::from_millis(1), PERIOD_60);
        drain.record_presented(seq, Some(target + PERIOD_60), PERIOD_60);
    }
    assert!(matches!(drain.phase(), DrainPhase::PendingSkip { .. }));
    drain.on_gap();
    assert!(matches!(
        drain.phase(),
        DrainPhase::AwaitingProbe { after_seq: 5, .. }
    ));
}

#[test]
fn skipped_tick_reserves_last_target_blocking_mid_refresh_rested_now() {
    let t0 = rune_core::time::now();
    let mut core = DisplayLinkCore::new(PERIOD_60);
    let _ = core.start();

    // Tick 0 and Tick 1 draw normally with 1-refresh lead, both land 1 refresh late -> arms skip.
    let target0 = t0 + PERIOD_60;
    assert_eq!(core.claim(Some(target0), t0), Opportunity::Tick(target0));
    core.presented(t0 + Duration::from_millis(1));
    core.note_submitted(1, target0, Duration::from_millis(1));

    let t1 = t0 + PERIOD_60;
    let target1 = t1 + PERIOD_60;
    assert_eq!(core.claim(Some(target1), t1), Opportunity::Tick(target1));
    core.presented(t1 + Duration::from_millis(1));
    core.note_submitted(2, target1, Duration::from_millis(1));

    core.note_presented(1, Some(target0 + PERIOD_60));
    core.note_presented(2, Some(target1 + PERIOD_60));
    assert!(matches!(
        core.drain().phase(),
        DrainPhase::PendingSkip { .. }
    ));

    // Tick 2 at t2 is skipped to drain the queue, reserving target2 (`t0 + 3 * PERIOD_60`).
    let t2 = t0 + PERIOD_60 * 2;
    let target2 = t2 + PERIOD_60;
    assert_eq!(core.claim(Some(target2), t2), Opportunity::Wait);

    // Mid-refresh wake at `t2 + 10 ms` is > 1.5 * PERIOD_60 (25.67 ms) past `last_present`
    // (`t1 + 1 ms`), yet `last_target == target2 > now`, so `rested()` stays false and does NOT
    // sneak an `Opportunity::Now` into the skipped refresh!
    let mid_skip = t2 + Duration::from_millis(10);
    assert_eq!(core.claim(None, mid_skip), Opportunity::Wait);

    // Tick 3 resumes drawing cleanly right on phase.
    let t3 = t0 + PERIOD_60 * 3;
    let target3 = t3 + PERIOD_60;
    assert_eq!(core.claim(Some(target3), t3), Opportunity::Tick(target3));
}

#[test]
fn urgent_admission_bypasses_pending_skip_and_keeps_skip_armed_for_next_tick() {
    let t0 = rune_core::time::now();
    let mut core = DisplayLinkCore::new(PERIOD_60);
    let _ = core.start();

    let target1 = t0 + PERIOD_60;
    assert_eq!(core.claim(Some(target1), t0), Opportunity::Tick(target1));
    core.presented(t0 + Duration::from_millis(1));
    core.note_submitted(1, target1, Duration::from_millis(1));

    let t1 = t0 + PERIOD_60;
    let target2 = t1 + PERIOD_60;
    assert_eq!(core.claim(Some(target2), t1), Opportunity::Tick(target2));
    core.presented(t1 + Duration::from_millis(1));
    core.note_submitted(2, target2, Duration::from_millis(1));

    core.note_presented(1, Some(target1 + PERIOD_60));
    core.note_presented(2, Some(target2 + PERIOD_60));
    assert!(matches!(
        core.drain().phase(),
        DrainPhase::PendingSkip { .. }
    ));

    // Urgent tick draws instead of being skipped, leaving PendingSkip armed.
    core.admit_once();
    let t2 = t0 + PERIOD_60 * 2;
    let target3 = t2 + PERIOD_60;
    assert_eq!(core.claim(Some(target3), t2), Opportunity::Tick(target3));
    core.presented(t2 + Duration::from_millis(1));
    assert!(matches!(
        core.drain().phase(),
        DrainPhase::PendingSkip { .. }
    ));

    // Next normal tick executes the skip.
    let t3 = t0 + PERIOD_60 * 3;
    let target4 = t3 + PERIOD_60;
    assert_eq!(core.claim(Some(target4), t3), Opportunity::Wait);
}

#[test]
fn static_display_offset_probes_once_latches_floor_and_still_drains_extra_lag() {
    let mut sim = SimFifo::new(PERIOD_60, 2, 2);
    sim.static_offset = PERIOD_60; // Display always reports +16.67 ms even at depth 0.

    for k in 0..200u64 {
        let extra = if k == 80 { 1 } else { 0 };
        let _ = sim.step_tick(k, Duration::ZERO, Duration::from_millis(1), extra);
    }
    sim.flush(200);

    // 1 initial probe skip to learn the static +16.67 ms floor + 1 skip to drain the k=80 hiccup.
    assert_eq!(
        sim.skips, 2,
        "expected 1 floor probe + 1 hiccup drain, got {:?}",
        sim.skip_ticks
    );
    assert_eq!(sim.core.drain().floor(), PERIOD_60 + STEADY_JITTER);
    assert_eq!(sim.current_queue_depth(199), 0);

    // If the display's offset later drops back to 0, floor lowers automatically.
    sim.static_offset = Duration::ZERO;
    for k in 200..220u64 {
        let _ = sim.step_tick(k, Duration::ZERO, Duration::from_millis(1), 0);
    }
    sim.flush(220);
    assert_eq!(sim.core.drain().floor(), STEADY_JITTER);
    assert_eq!(sim.skips, 2);
}

#[test]
fn non_drainable_lag_after_healthy_baseline_backs_off_exponentially() {
    let t0 = rune_core::time::now();
    let mut drain = PresentDrain::new();
    let mut seq = 1u64;

    // Establish healthy 0.1 ms baseline on this display.
    let submit_and_present = |d: &mut PresentDrain, s: &mut u64, lag: Duration| {
        let target = t0 + PERIOD_60 * (*s as u32);
        d.record_submitted(*s, target, Duration::from_millis(1), PERIOD_60);
        d.record_presented(*s, Some(target + lag), PERIOD_60);
        *s += 1;
    };
    submit_and_present(&mut drain, &mut seq, STEADY_JITTER);
    assert_eq!(drain.min_seen_lag(), Some(STEADY_JITTER));

    // Now every frame lags by 1 refresh even across probe skips (e.g. sustained GPU overload or
    // 60 Hz WindowServer lock on 120 Hz link). Cooldown doubles: 4 -> 8 -> 16 -> 32 -> 60.
    let mut observed_cooldowns = Vec::new();
    for _ in 0..5 {
        while !matches!(drain.phase(), DrainPhase::PendingSkip { .. }) {
            submit_and_present(&mut drain, &mut seq, PERIOD_60);
        }
        let last = t0 + PERIOD_60 * (seq as u32 - 1);
        assert_eq!(
            drain.on_tick_opportunity(Some(last), last + PERIOD_60, PERIOD_60, false, false),
            TickDecision::Skip
        );
        // Post-skip frame still lags by 1 refresh -> backoff, floor stays ZERO.
        submit_and_present(&mut drain, &mut seq, PERIOD_60);
        assert_eq!(drain.floor(), Duration::ZERO);
        if let DrainPhase::Monitoring { cooldown_left, .. } = drain.phase() {
            observed_cooldowns.push(cooldown_left);
        } else {
            panic!("expected Monitoring with backoff, got {:?}", drain.phase());
        }
    }
    assert_eq!(observed_cooldowns, vec![4, 8, 16, 32, 60]);

    // A single healthy frame resets backoff immediately.
    submit_and_present(&mut drain, &mut seq, STEADY_JITTER);
    assert_eq!(drain.phase(), DrainPhase::default());
}

#[test]
fn discarded_untracked_transactional_stop_and_period_change_behave_cleanly() {
    let t0 = rune_core::time::now();
    let mut core = DisplayLinkCore::new(PERIOD_60);
    let _ = core.start();

    // Discarded reacquired drawable (not in in_flight) is ignored without disturbing state.
    core.note_submitted(1, t0 + PERIOD_60, Duration::from_millis(1));
    core.note_presented(99, None); // > 1: drains seq 1 safely
    core.note_submitted(100, t0 + PERIOD_60 * 2, Duration::from_millis(1));
    core.note_submitted(102, t0 + PERIOD_60 * 3, Duration::from_millis(1));
    core.note_presented(100, Some(t0 + PERIOD_60 * 3));
    // Untracked seq 101 (dropped during Reacquire) does not match seq 102 and leaves seq 102 intact.
    core.note_presented(101, None);
    core.note_presented(102, Some(t0 + PERIOD_60 * 4));
    assert!(matches!(
        core.drain().phase(),
        DrainPhase::PendingSkip { .. }
    ));

    // Transactional frame cancels an armed skip without touching learned baseline.
    core.note_transactional_frame();
    assert!(matches!(
        core.drain().phase(),
        DrainPhase::Monitoring {
            consecutive_late: 0,
            ..
        }
    ));

    // Metal-discarded presented drawable resets late counter and cancels pending skip.
    core.note_submitted(103, t0 + PERIOD_60 * 4, Duration::from_millis(1));
    core.note_submitted(104, t0 + PERIOD_60 * 5, Duration::from_millis(1));
    core.note_submitted(105, t0 + PERIOD_60 * 6, Duration::from_millis(1));
    core.note_presented(103, Some(t0 + PERIOD_60 * 5));
    core.note_presented(104, Some(t0 + PERIOD_60 * 6));
    assert!(matches!(
        core.drain().phase(),
        DrainPhase::PendingSkip { .. }
    ));
    core.note_presented(105, None);
    assert!(matches!(
        core.drain().phase(),
        DrainPhase::Monitoring {
            consecutive_late: 0,
            ..
        }
    ));

    // Early presentation (`shown < target`) produces zero lag without underflow.
    core.note_submitted(106, t0 + PERIOD_60 * 10, Duration::from_millis(1));
    core.note_presented(106, Some(t0 + PERIOD_60 * 10 - Duration::from_millis(1)));
    assert_eq!(core.drain().min_seen_lag(), Some(Duration::ZERO));

    // `stop()` and `reset_drain()` clear in-flight / phase while keeping display `min_seen_lag`.
    let _ = core.stop();
    assert_eq!(core.drain().phase(), DrainPhase::default());
    assert_eq!(core.drain().min_seen_lag(), Some(Duration::ZERO));
    core.reset_drain();
    assert_eq!(core.drain().min_seen_lag(), Some(Duration::ZERO));

    // Small NTSC wobble (59.94 Hz vs 60 Hz) preserves display floor/baseline.
    core.set_period(Duration::from_nanos(16_683_333));
    assert_eq!(core.drain().min_seen_lag(), Some(Duration::ZERO));

    // Major refresh change (60 Hz -> 120 Hz) or display move resets display baseline.
    core.set_period(PERIOD_120);
    assert_eq!(core.drain().min_seen_lag(), None);
    assert_eq!(core.drain().floor(), Duration::ZERO);

    core.note_submitted(107, t0 + PERIOD_120, Duration::from_millis(1));
    core.note_presented(107, Some(t0 + PERIOD_120));
    assert_eq!(core.drain().min_seen_lag(), Some(Duration::ZERO));
    core.reset_display_drain();
    assert_eq!(core.drain().min_seen_lag(), None);
}

#[test]
fn cpu_overrun_advances_last_target_preventing_immediate_burst_without_layer_hook() {
    let t0 = rune_core::time::now();
    let mut core = DisplayLinkCore::new(PERIOD_60);
    let _ = core.start();

    // Tick 0 targets t0 + 16.67 ms, sleeps 40 ms, submits at t0 + 40.5 ms.
    assert_eq!(
        core.claim(Some(t0 + PERIOD_60), t0),
        Opportunity::Tick(t0 + PERIOD_60)
    );
    let submitted = t0 + Duration::from_micros(40_500);
    core.presented(submitted);

    // Stale tick targeting t0 + 50 ms arrives 2.5 ms later (`> 2 ms min_present_gap`):
    // because `last_target` advanced to 40.5 ms and `50 ms < 40.5 + 12.5 ms`, it waits instead
    // of stacking a second drawable directly behind the late frame.
    let stale_target = t0 + PERIOD_60 * 3; // 50.0 ms
    assert_eq!(
        core.claim(Some(stale_target), t0 + Duration::from_millis(43)),
        Opportunity::Wait
    );

    // Next fresh tick at 50 ms targeting 66.67 ms (`>= 40.5 + 12.5 ms`) draws cleanly.
    let next_target = t0 + PERIOD_60 * 4; // 66.67 ms
    assert_eq!(
        core.claim(Some(next_target), t0 + PERIOD_60 * 3),
        Opportunity::Tick(next_target)
    );
}

#[test]
fn relapsing_tight_lead_holds_one_refresh_deeper_and_backs_off_probes() {
    let t0 = rune_core::time::now();
    let mut drain = PresentDrain::new();
    let mut seq = 1u64;
    let mut last_target = None;
    let mut skips = 0u32;

    let step = |d: &mut PresentDrain,
                s: &mut u64,
                lt: &mut Option<Instant>,
                sk: &mut u32,
                at: Instant,
                lag: Duration| {
        let decision = d.on_tick_opportunity(*lt, at, PERIOD_60, false, false);
        *lt = Some(at);
        if decision == TickDecision::Skip {
            *sk += 1;
            return true;
        }
        d.record_submitted(*s, at, Duration::from_millis(1), PERIOD_60);
        d.record_presented(*s, Some(at + lag), PERIOD_60);
        *s += 1;
        false
    };

    // Two slip-then-drain cycles inside STABLE_WINDOW drain normally (relapses 0 -> 1).
    let mut k = 1u32;
    for expected_skips in 1..=2u32 {
        step(&mut drain, &mut seq, &mut last_target, &mut skips, t0 + PERIOD_60 * k, PERIOD_60);
        k += 1;
        step(&mut drain, &mut seq, &mut last_target, &mut skips, t0 + PERIOD_60 * k, PERIOD_60);
        k += 1;
        assert!(step(&mut drain, &mut seq, &mut last_target, &mut skips, t0 + PERIOD_60 * k, PERIOD_60));
        k += 1;
        assert_eq!(skips, expected_skips);
        assert!(!drain.is_holding());
        // Post-skip lands back at 0 lag.
        step(&mut drain, &mut seq, &mut last_target, &mut skips, t0 + PERIOD_60 * k, Duration::ZERO);
        k += 1;
    }

    // Third relapse within STABLE_WINDOW enters Holding instead of skipping again.
    step(&mut drain, &mut seq, &mut last_target, &mut skips, t0 + PERIOD_60 * k, PERIOD_60);
    k += 1;
    let hold_start = t0 + PERIOD_60 * k + PERIOD_60;
    step(&mut drain, &mut seq, &mut last_target, &mut skips, t0 + PERIOD_60 * k, PERIOD_60);
    k += 1;
    assert!(drain.is_holding());
    assert_eq!(skips, 2);

    // Steady 1-refresh lag triggers no skips until each doubled probe deadline (15, 30, 60, 120, 240 s).
    let mut probe_base = hold_start;
    for expected_hold_secs in [15u64, 30, 60, 120, 240] {
        let before_due = probe_base + Duration::from_secs(expected_hold_secs) - Duration::from_millis(50);
        step(&mut drain, &mut seq, &mut last_target, &mut skips, before_due, PERIOD_60);
        assert!(drain.is_holding());

        let due = probe_base + Duration::from_secs(expected_hold_secs) + Duration::from_millis(5);
        last_target = Some(due - PERIOD_60);
        for off in 0..2u32 {
            step(&mut drain, &mut seq, &mut last_target, &mut skips, due + PERIOD_60 * off, PERIOD_60);
        }
        assert!(step(&mut drain, &mut seq, &mut last_target, &mut skips, due + PERIOD_60 * 2, PERIOD_60));
        // Probe succeeds briefly, then immediately relapses -> re-holds with doubled duration.
        let post = due + PERIOD_60 * 3;
        step(&mut drain, &mut seq, &mut last_target, &mut skips, post, Duration::ZERO);
        step(&mut drain, &mut seq, &mut last_target, &mut skips, post + PERIOD_60, PERIOD_60);
        step(&mut drain, &mut seq, &mut last_target, &mut skips, post + PERIOD_60 * 2, PERIOD_60);
        assert!(drain.is_holding(), "must re-hold after relapse following {expected_hold_secs}s probe");
        probe_base = post + PERIOD_60 * 3;
        let _ = k;
    }
}

#[test]
fn holding_drains_depth_two_to_one_and_recovers_after_stable_window() {
    let t0 = rune_core::time::now();
    let mut drain = PresentDrain::new();
    let mut seq = 1u64;
    let mut fire = |d: &mut PresentDrain, at: Instant, lag: Duration| -> TickDecision {
        let dec = d.on_tick_opportunity(Some(at - PERIOD_60), at, PERIOD_60, false, false);
        if dec == TickDecision::Draw {
            d.record_submitted(seq, at, Duration::from_millis(1), PERIOD_60);
            d.record_presented(seq, Some(at + lag), PERIOD_60);
            seq += 1;
        }
        dec
    };

    // Drive into Holding at `floor + PERIOD_60` (2 drains + 1 relapse).
    let mut t = t0 + PERIOD_60;
    for _ in 0..2 {
        fire(&mut drain, t, PERIOD_60); t += PERIOD_60;
        fire(&mut drain, t, PERIOD_60); t += PERIOD_60;
        assert_eq!(fire(&mut drain, t, PERIOD_60), TickDecision::Skip); t += PERIOD_60;
        fire(&mut drain, t, Duration::ZERO); t += PERIOD_60;
    }
    fire(&mut drain, t, PERIOD_60); t += PERIOD_60;
    fire(&mut drain, t, PERIOD_60);
    let hold_at = t + PERIOD_60;
    assert!(drain.is_holding());

    // Queue backup to depth 2 (`2 * PERIOD_60`) still drains 1 refresh back to `PERIOD_60`.
    t += PERIOD_60;
    fire(&mut drain, t, PERIOD_60 * 2); t += PERIOD_60;
    fire(&mut drain, t, PERIOD_60 * 2); t += PERIOD_60;
    assert_eq!(fire(&mut drain, t, PERIOD_60 * 2), TickDecision::Skip); t += PERIOD_60;
    fire(&mut drain, t, PERIOD_60); t += PERIOD_60;
    fire(&mut drain, t, PERIOD_60);
    assert!(drain.is_holding());
    assert_eq!(drain.phase(), DrainPhase::default());

    // Once INITIAL_HOLD elapses, probe drains 1 -> 0 and stays clean for STABLE_WINDOW -> Nominal.
    let mut p = hold_at + INITIAL_HOLD + PERIOD_60;
    fire(&mut drain, p, PERIOD_60); p += PERIOD_60;
    fire(&mut drain, p, PERIOD_60); p += PERIOD_60;
    assert_eq!(fire(&mut drain, p, PERIOD_60), TickDecision::Skip); p += PERIOD_60;
    fire(&mut drain, p, Duration::ZERO);
    let clean_start = p;
    fire(&mut drain, clean_start + STABLE_WINDOW + PERIOD_60, Duration::ZERO);
    assert!(!drain.is_holding());

    // Back in Nominal: a single new slip drains immediately rather than holding.
    let mut r = clean_start + STABLE_WINDOW + PERIOD_60 * 2;
    fire(&mut drain, r, PERIOD_60); r += PERIOD_60;
    fire(&mut drain, r, PERIOD_60); r += PERIOD_60;
    assert_eq!(fire(&mut drain, r, PERIOD_60), TickDecision::Skip);
}

#[test]
fn stability_survives_reset_queue_and_clears_on_reset_for_display() {
    let t0 = rune_core::time::now();
    let mut drain = PresentDrain::new();
    let mut seq = 1u64;
    let mut t = t0 + PERIOD_60;
    let mut fire = |d: &mut PresentDrain, at: Instant, lag: Duration| {
        if d.on_tick_opportunity(Some(at - PERIOD_60), at, PERIOD_60, false, false) == TickDecision::Draw {
            d.record_submitted(seq, at, Duration::from_millis(1), PERIOD_60);
            d.record_presented(seq, Some(at + lag), PERIOD_60);
            seq += 1;
        }
    };
    for _ in 0..2 {
        fire(&mut drain, t, PERIOD_60); t += PERIOD_60;
        fire(&mut drain, t, PERIOD_60); t += PERIOD_60;
        fire(&mut drain, t, PERIOD_60); t += PERIOD_60;
        fire(&mut drain, t, Duration::ZERO); t += PERIOD_60;
    }
    fire(&mut drain, t, PERIOD_60); t += PERIOD_60;
    fire(&mut drain, t, PERIOD_60);
    assert!(drain.is_holding());

    drain.reset_queue();
    assert!(drain.is_holding(), "stop/surface replace must preserve learned hold");
    drain.reset_for_display();
    assert!(!drain.is_holding(), "display move/refresh change must clear learned hold");
}

#[test]
fn slipped_first_probe_latches_static_floor_from_lag_before() {
    let t0 = rune_core::time::now();
    let mut drain = PresentDrain::new();
    let mut seq = 1u64;
    let mut submit = |d: &mut PresentDrain, k: u32, lag: Duration| {
        let tgt = t0 + PERIOD_60 * k;
        d.record_submitted(seq, tgt, Duration::from_millis(1), PERIOD_60);
        d.record_presented(seq, Some(tgt + lag), PERIOD_60);
        seq += 1;
    };
    submit(&mut drain, 1, PERIOD_60);
    submit(&mut drain, 2, PERIOD_60);
    assert_eq!(
        drain.on_tick_opportunity(Some(t0 + PERIOD_60 * 2), t0 + PERIOD_60 * 3, PERIOD_60, false, false),
        TickDecision::Skip
    );
    // Post-skip probe frame happens to slip an extra refresh (`2 * PERIOD_60`): must still latch
    // `floor = PERIOD_60` (from `lag_before`), not `0` and not `2 * PERIOD_60`.
    submit(&mut drain, 4, PERIOD_60 * 2);
    assert_eq!(drain.floor(), PERIOD_60);
    assert_eq!(drain.phase(), DrainPhase::default());
}