use std::time::Duration;

use rune::time::Instant;
use rune::{FrameCacheCounts, FrameOutcome, FrameStage, StageBoundary, SurfaceCounts};

use super::*;

#[global_allocator]
static ALLOC: procwatch::alloc::Counting = procwatch::alloc::Counting::system();

fn t(base: Instant, us: u64) -> Instant {
    base + Duration::from_micros(us)
}

fn cache_counts(mh: u32, mm: u32, ph: u32, pm: u32) -> FrameCacheCounts {
    let mut c = FrameCacheCounts::default();
    c.memo_hits = mh;
    c.memo_misses = mm;
    c.paint_hits = ph;
    c.paint_misses = pm;
    c
}

#[test]
fn config_validation_rejects_invalid_values() {
    assert_eq!(
        WindowMonitor::new(MonitorConfig { work_budget: Duration::ZERO, ..Default::default() })
            .err(),
        Some(ConfigError::ZeroWorkBudget)
    );
    assert_eq!(
        WindowMonitor::new(MonitorConfig { minimum_samples: 0, ..Default::default() }).err(),
        Some(ConfigError::InvalidMinimumSamples)
    );
    assert_eq!(
        WindowMonitor::new(MonitorConfig { minimum_samples: 1_001, ..Default::default() }).err(),
        Some(ConfigError::InvalidMinimumSamples)
    );
    for bad in [-0.1, f64::NAN, f64::INFINITY] {
        assert_eq!(
            WindowMonitor::new(MonitorConfig {
                unchanged_hz_threshold: bad,
                ..Default::default()
            })
            .err(),
            Some(ConfigError::InvalidRateThreshold)
        );
        assert_eq!(
            WindowMonitor::new(MonitorConfig { quiet_drawn_hz: bad, ..Default::default() }).err(),
            Some(ConfigError::InvalidRateThreshold)
        );
    }
    assert!(WindowMonitor::new(MonitorConfig::default()).is_ok());
}

#[test]
fn exclusive_stage_unwinding_pacing_separation_and_cache_rates() {
    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    mon.set_visible(true);
    let base = rune::time::now();

    mon.observe_stage_parts(t(base, 0), FrameStage::TextWarm, StageBoundary::Begin, None);
    mon.observe_stage_parts(t(base, 500), FrameStage::TextWarm, StageBoundary::End, None);

    let events = [
        (0, FrameStage::Redraw, StageBoundary::Begin),
        (200, FrameStage::Runtime, StageBoundary::Begin),
        (300, FrameStage::Commit, StageBoundary::Begin),
        (400, FrameStage::View, StageBoundary::Begin),
        (800, FrameStage::View, StageBoundary::End),
        (900, FrameStage::Layout, StageBoundary::Begin),
        (1000, FrameStage::Text, StageBoundary::Begin),
        (1100, FrameStage::SystemFontFallback, StageBoundary::Begin),
        (1400, FrameStage::SystemFontFallback, StageBoundary::End),
        (1500, FrameStage::Text, StageBoundary::Begin),
        (1700, FrameStage::Text, StageBoundary::End),
        (1800, FrameStage::Text, StageBoundary::End),
        (2300, FrameStage::Layout, StageBoundary::End),
        (2500, FrameStage::Commit, StageBoundary::End),
        (2600, FrameStage::Paint, StageBoundary::Begin),
        (3100, FrameStage::Paint, StageBoundary::End),
        (3200, FrameStage::Runtime, StageBoundary::End),
        (3300, FrameStage::Encode, StageBoundary::Begin),
        (4300, FrameStage::Encode, StageBoundary::End),
        (4500, FrameStage::Present, StageBoundary::Begin),
        (5500, FrameStage::Present, StageBoundary::End),
        (6000, FrameStage::Redraw, StageBoundary::End),
    ];
    for (us, stage, boundary) in events {
        mon.observe_stage_parts(t(base, us), stage, boundary, Some(0));
    }

    mon.observe_encoded_parts(
        t(base, 6_000),
        0,
        FrameOutcome::Drawn,
        Some(3.0),
        Some(2.0),
        Some(Duration::from_millis(8)),
        Some(cache_counts(99, 1, 95, 5)),
    );
    mon.record_cache(0, CacheCounts::new(990, 10));

    let snap = mon.snapshot(t(base, 6_000));
    assert_eq!(snap.eligible_stage_frames(), 1);
    let sample = snap.frames().next().unwrap();
    assert_eq!(sample.work, Some(Duration::from_millis(5)));
    assert_eq!(sample.input_to_frame, Some(Duration::from_millis(8)));
    assert!(sample.ui_alloc.is_some());

    let st = sample.stages.unwrap();
    assert_eq!(st.get(FrameStage::Redraw), Duration::from_micros(1_000));
    assert_eq!(st.get(FrameStage::Runtime), Duration::from_micros(300));
    assert_eq!(st.get(FrameStage::Commit), Duration::from_micros(400));
    assert_eq!(st.get(FrameStage::View), Duration::from_micros(400));
    assert_eq!(st.get(FrameStage::Layout), Duration::from_micros(600));
    assert_eq!(st.get(FrameStage::Text), Duration::from_micros(500));
    assert_eq!(st.get(FrameStage::SystemFontFallback), Duration::from_micros(300));
    assert_eq!(st.get(FrameStage::Paint), Duration::from_micros(500));
    assert_eq!(st.get(FrameStage::Encode), Duration::from_micros(1_000));
    assert_eq!(st.get(FrameStage::Present), Duration::from_micros(1_000));
    assert_eq!(st.pacing_calls(), Duration::from_micros(1_000));
    assert_eq!(st.largest_non_pacing_stage(), Some(FrameStage::Encode));
    assert_eq!(snap.dominant_breach_stage(), Some(FrameStage::Encode));
    assert_eq!(snap.mean_stages(), Some(st));

    let cs = snap.cache_summary();
    assert!((cs.memo.hit_rate().unwrap() - 0.99).abs() < 1e-12);
    assert!((cs.paint.hit_rate().unwrap() - 0.95).abs() < 1e-12);
    assert!((snap.app_cache(0).hit_rate().unwrap() - 0.99).abs() < 1e-12);
    assert_eq!(snap.app_cache(1).hit_rate(), None);
}

#[test]
fn invalid_stage_sequences_drop_only_stage_attribution_and_recover_next_frame() {
    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    mon.set_visible(true);
    let base = rune::time::now();

    mon.observe_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(0));
    mon.observe_stage_parts(t(base, 100), FrameStage::Runtime, StageBoundary::Begin, Some(0));
    mon.observe_stage_parts(t(base, 200), FrameStage::Paint, StageBoundary::End, Some(0));
    mon.observe_stage_parts(t(base, 300), FrameStage::Redraw, StageBoundary::End, Some(0));
    mon.observe_encoded_parts(t(base, 300), 0, FrameOutcome::Drawn, Some(1.0), Some(1.0), None, None);

    mon.observe_stage_parts(t(base, 1_000), FrameStage::Redraw, StageBoundary::Begin, Some(1));
    mon.observe(rune::FrameObservation::Interrupted);
    mon.observe_stage_parts(t(base, 1_500), FrameStage::Redraw, StageBoundary::End, Some(1));
    mon.observe_encoded_parts(t(base, 1_500), 1, FrameOutcome::Drawn, Some(1.5), Some(0.5), None, None);

    mon.observe_stage_parts(t(base, 2_000), FrameStage::Redraw, StageBoundary::Begin, Some(2));
    mon.observe_stage_parts(t(base, 1_900), FrameStage::Runtime, StageBoundary::Begin, Some(2));
    mon.observe_stage_parts(t(base, 2_500), FrameStage::Redraw, StageBoundary::End, Some(2));
    mon.observe_encoded_parts(t(base, 2_500), 2, FrameOutcome::Drawn, Some(1.0), Some(0.5), None, None);

    mon.observe_stage_parts(t(base, 3_000), FrameStage::Redraw, StageBoundary::Begin, Some(3));
    for d in 1..=65u64 {
        mon.observe_stage_parts(t(base, 3_000 + d), FrameStage::Text, StageBoundary::Begin, Some(3));
    }
    mon.observe_encoded_parts(t(base, 3_500), 3, FrameOutcome::Drawn, Some(1.0), Some(0.5), None, None);

    mon.observe_stage_parts(t(base, 4_000), FrameStage::Redraw, StageBoundary::Begin, Some(4));
    mon.observe_stage_parts(t(base, 4_100), FrameStage::Runtime, StageBoundary::Begin, Some(4));
    mon.observe_stage_parts(t(base, 5_000), FrameStage::Redraw, StageBoundary::Begin, Some(4));
    mon.observe_stage_parts(t(base, 5_100), FrameStage::Paint, StageBoundary::Begin, Some(4));
    mon.observe_stage_parts(t(base, 5_600), FrameStage::Paint, StageBoundary::End, Some(4));
    mon.observe_stage_parts(t(base, 5_800), FrameStage::Redraw, StageBoundary::End, Some(4));
    mon.observe_encoded_parts(t(base, 5_800), 4, FrameOutcome::Drawn, Some(2.0), Some(1.0), None, None);

    let snap = mon.snapshot(t(base, 5_800));
    let frames: Vec<_> = snap.frames().collect();
    assert_eq!(frames.len(), 5);
    for f in &frames[..4] {
        assert!(f.work.is_some());
        assert!(f.stages.is_none());
        assert!(f.ui_alloc.is_none());
    }
    assert_eq!(frames[4].work, Some(Duration::from_millis(3)));
    assert_eq!(frames[4].stages.unwrap().get(FrameStage::Paint), Duration::from_micros(500));
    assert_eq!(snap.eligible_stage_frames(), 1);
}

#[test]
fn gate_capture_armed_trigger_freeze_at_caller_instant_and_peak_expiry() {
    let cfg = MonitorConfig {
        work_budget: Duration::from_millis(5),
        minimum_samples: 5,
        peak_hold: Duration::from_millis(1_000),
        ..Default::default()
    };
    let mut mon = WindowMonitor::new(cfg).unwrap();
    let gate = mon.gate();
    assert!(!gate.enabled());

    mon.set_visible(true);
    assert!(gate.enabled());

    let base = rune::time::now();
    mon.control(Control::Arm, base);
    assert_eq!(mon.snapshot(base).capture(), Capture::ArmedTrigger);

    mon.observe_encoded_parts(t(base, 0), 0, FrameOutcome::Drawn, Some(1.0), Some(1.0), None, None);
    mon.observe_encoded_parts(t(base, 200_000), 1, FrameOutcome::Drawn, Some(1.5), Some(1.0), None, None);
    mon.observe_encoded_parts(t(base, 600_000), 2, FrameOutcome::Drawn, Some(4.0), Some(2.5), None, None);
    assert!(!gate.enabled());
    assert_eq!(mon.snapshot(t(base, 600_000)).capture(), Capture::Frozen);

    mon.observe_encoded_parts(t(base, 700_000), 3, FrameOutcome::Drawn, Some(20.0), Some(10.0), None, None);

    let pinned = mon.snapshot(base + Duration::from_secs(10));
    assert_eq!(pinned.frames().count(), 3);
    assert_eq!(pinned.recent_breaches().count(), 1);
    assert_eq!(pinned.held_peak().unwrap().seq, 2);
    assert!(matches!(pinned.activity(), Activity::Active { .. }));

    // Freezing an already-idle window at `idle_at` MUST pin at `idle_at` (Idle), never jump back to last frame!
    mon.control(Control::Resume, base + Duration::from_secs(10));
    let idle_base = base + Duration::from_secs(11);
    mon.observe_encoded_parts(idle_base, 4, FrameOutcome::Drawn, Some(1.0), Some(0.5), None, None);
    let freeze_at = idle_base + Duration::from_secs(5);
    mon.control(Control::Freeze, freeze_at);
    assert_eq!(mon.snapshot(freeze_at + Duration::from_secs(10)).activity(), Activity::Idle);
    assert_eq!(mon.snapshot(freeze_at + Duration::from_secs(10)).held_peak(), None);

    // Value-owned peak survives eviction from the 180-entry plot ring.
    mon.control(Control::Resume, freeze_at + Duration::from_secs(1));
    let p_base = freeze_at + Duration::from_secs(2);
    mon.observe_encoded_parts(p_base, 10, FrameOutcome::Drawn, Some(8.0), Some(2.0), None, None);
    for i in 1..=200u64 {
        mon.observe_encoded_parts(
            p_base + Duration::from_millis(i * 2),
            10 + i,
            FrameOutcome::Drawn,
            Some(0.5),
            Some(0.5),
            None,
            None,
        );
    }
    let after_plot_evict = mon.snapshot(p_base + Duration::from_millis(500));
    assert_eq!(after_plot_evict.frames().count(), 180);
    assert_eq!(after_plot_evict.held_peak().unwrap().seq, 10);
    assert_eq!(after_plot_evict.worst().unwrap().work, Some(Duration::from_millis(1)));
    // 2 breaches (seq 2 and seq 10) out of 205 frames -> rank 204 is at/above budget.
    assert_eq!(after_plot_evict.verdict(), BudgetVerdict::Breach);
    // Adding 200 calm frames brings n=405 (rank 403, 405 - 2 == 403 -> Calm).
    for i in 201..=400u64 {
        mon.observe_encoded_parts(
            p_base + Duration::from_millis(i * 2),
            10 + i,
            FrameOutcome::Drawn,
            Some(0.5),
            Some(0.5),
            None,
            None,
        );
    }
    assert_eq!(mon.snapshot(p_base + Duration::from_millis(900)).verdict(), BudgetVerdict::Calm);

    mon.control(Control::Clear, p_base + Duration::from_secs(1));
    let cleared = mon.snapshot(p_base + Duration::from_secs(1));
    assert_eq!(cleared.frames().count(), 0);
    assert_eq!(cleared.recent_breaches().count(), 0);
    assert_eq!(cleared.held_peak(), None);
    assert_eq!(cleared.verdict(), BudgetVerdict::Warming { count: 0, target: 5 });
}

#[test]
fn activity_handles_high_hz_rest_idle_phantom_wake_zero_threshold_and_surface() {
    let mut mon = WindowMonitor::new(MonitorConfig {
        unchanged_hz_threshold: 0.0,
        ..Default::default()
    })
    .unwrap();
    mon.set_visible(true);
    let base = rune::time::now();
    mon.observe_encoded_parts(base, 0, FrameOutcome::Drawn, Some(1.0), Some(0.5), None, None);
    // Even with unchanged_hz_threshold == 0.0, an idle window must report Idle, NEVER PhantomWake(0.0).
    assert_eq!(mon.snapshot(base + Duration::from_secs(3)).activity(), Activity::Idle);

    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    mon.set_visible(true);
    assert_eq!(mon.snapshot(base).activity(), Activity::Unknown);

    for i in 0..500u64 {
        mon.observe_encoded_parts(
            base + Duration::from_millis(i * 2),
            i,
            FrameOutcome::Drawn,
            Some(0.5),
            Some(0.5),
            None,
            None,
        );
    }
    let active = mon.snapshot(base + Duration::from_secs(1)).activity();
    assert!(matches!(active, Activity::Active { drawn_hz } if drawn_hz > 200.0));
    assert_eq!(mon.snapshot(base + Duration::from_secs(4)).activity(), Activity::Idle);

    mon.rest(base + Duration::from_secs(4));
    assert_eq!(mon.snapshot(base + Duration::from_secs(4)).activity(), Activity::Rest);

    let before_len = mon.snapshot(base + Duration::from_secs(5)).latency().len();
    let pw_base = base + Duration::from_secs(5);
    for i in 0..40u64 {
        mon.observe_encoded_parts(
            pw_base + Duration::from_millis(i * 25),
            1_000 + i,
            FrameOutcome::Unchanged,
            None,
            None,
            None,
            None,
        );
    }
    let pw_snap = mon.snapshot(pw_base + Duration::from_secs(1));
    assert_eq!(pw_snap.latency().len(), before_len);
    assert!(matches!(pw_snap.activity(), Activity::PhantomWake { unchanged_hz } if unchanged_hz >= 10.0));

    mon.control(Control::Clear, base + Duration::from_secs(19));
    let s_base = base + Duration::from_secs(20);
    let counts = |redraws, presents| {
        let mut c = SurfaceCounts::default();
        c.redraws = redraws;
        c.presents = presents;
        c
    };
    mon.surface(s_base, counts(10, 10));
    mon.surface(s_base + Duration::from_secs(1), counts(70, 70));
    assert!(matches!(
        mon.snapshot(s_base + Duration::from_secs(1)).activity(),
        Activity::Active { drawn_hz } if (drawn_hz - 60.0).abs() < 1.0
    ));
    mon.surface(s_base + Duration::from_secs(2), counts(1, 1));
    assert_eq!(mon.snapshot(s_base + Duration::from_secs(2)).activity(), Activity::Idle);
}

#[test]
fn non_finite_or_negative_upstream_timings_are_rejected_without_corrupting_histogram() {
    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    mon.set_visible(true);
    let base = rune::time::now();
    for (seq, (u, e)) in [
        (0, (f64::NAN, 1.0)),
        (1, (1.0, f64::INFINITY)),
        (2, (-0.5, 1.0)),
        (3, (1.0, -0.1)),
    ] {
        mon.observe_encoded_parts(t(base, seq * 1_000), seq, FrameOutcome::Drawn, Some(u), Some(e), None, None);
    }
    let snap = mon.snapshot(t(base, 5_000));
    assert!(snap.latency().is_empty());
    assert_eq!(snap.frames().count(), 4);
    assert!(snap.frames().all(|f| f.work.is_none()));
}

#[test]
fn steady_state_observations_allocate_zero_bytes_and_preserve_recorder_watermark() {
    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    mon.set_visible(true);
    mon.set_export_recording(true);
    let base = rune::time::now();
    let observe_frame = |mon: &mut WindowMonitor, i: u64| {
        let start = base + Duration::from_millis(i * 4);
        mon.observe_stage_parts(start, FrameStage::Redraw, StageBoundary::Begin, Some(i));
        mon.observe_stage_parts(start + Duration::from_micros(100), FrameStage::Layout, StageBoundary::Begin, Some(i));
        mon.observe_stage_parts(start + Duration::from_micros(600), FrameStage::Layout, StageBoundary::End, Some(i));
        mon.observe_stage_parts(start + Duration::from_micros(1_200), FrameStage::Redraw, StageBoundary::End, Some(i));
        mon.observe_encoded_parts(
            start + Duration::from_micros(1_200),
            i,
            FrameOutcome::Drawn,
            Some(0.8),
            Some(0.4),
            None,
            Some(cache_counts(99, 1, 90, 10)),
        );
        mon.record_cache(0, CacheCounts::new(10, 0));
        let snap = mon.snapshot(start + Duration::from_micros(1_200));
        let _ = std::hint::black_box(snap.latency().quantile(Quantile::P995));
        let _ = std::hint::black_box(snap.verdict());
        let _ = std::hint::black_box(snap.cache_summary());
        let _ = std::hint::black_box(snap.mean_stages());
        let _ = std::hint::black_box(snap.activity());
    };
    let warmup = DEFAULT_EXPORT_CAPACITY as u64;
    for i in 0..warmup {
        observe_frame(&mut mon, i);
    }

    let _ = rune_perf::take_allocated_bytes();
    let known = std::hint::black_box(vec![0u8; 512]);
    drop(known);

    let before_reqs = procwatch::alloc::thread_allocations();
    for i in warmup..warmup + 1_200 {
        observe_frame(&mut mon, i);
    }
    assert_eq!(procwatch::alloc::thread_allocations(), before_reqs);
    assert_eq!(rune_perf::take_allocated_bytes(), Some(512));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn process_history_and_demand_driven_sampler_clears_latest_on_last_lease_drop() {
    let sampler = ProcessSampler::default();
    assert_eq!(sampler.latest(), None);

    let lease = sampler.subscribe();
    lease.request();
    let deadline = rune::time::now() + Duration::from_secs(2);
    let mut got = None;
    while rune::time::now() < deadline {
        if let Some(s) = sampler.latest() {
            got = Some(s);
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(got.is_some());
    drop(lease);
    assert_eq!(sampler.latest(), None, "dropping last lease must clear stale sample");

    let mut hist = ProcessHistory::default();
    let base = rune::time::now();
    let mk = |secs: u64, rss: u64| {
        let mut usage = Usage::default();
        usage.resident = Some(rss);
        MemorySample { at: base + Duration::from_secs(secs), usage, heap_live_bytes: Some(1024) }
    };
    hist.push(mk(0, 100 << 20));
    hist.push(mk(2, 102 << 20));
    hist.push(mk(5, 105 << 20));
    hist.push(mk(1, 500 << 20));
    let slope = hist.rss_bytes_per_second().unwrap();
    assert!((slope - (1u64 << 20) as f64).abs() < 1.0, "slope={slope}");

    let r1_at = base + Duration::from_secs(6);
    hist.record_rest_reclaim(r1_at, 120 << 20, 100 << 20);
    assert_eq!(hist.last_rest_reclaim(), Some(RestReclaim { at: r1_at, delta_bytes: 20i128 << 20 }));
    assert_eq!(hist.last_rest_rss_drop_bytes(), Some(20i128 << 20));

    let r2_at = base + Duration::from_secs(7);
    hist.record_rest_reclaim(r2_at, 100 << 20, 110 << 20);
    assert_eq!(hist.last_rest_reclaim(), Some(RestReclaim { at: r2_at, delta_bytes: -(10i128 << 20) }));
    assert_eq!(hist.last_rest_rss_drop_bytes(), Some(-(10i128 << 20)));
}
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn process_sampler_generation_rejects_stale_inflight_completion() {
    let sampler = ProcessSampler::default();
    let lease1 = sampler.subscribe();
    let stale_gen = sampler.generation();
    drop(lease1);

    let _lease2 = sampler.subscribe();
    let fresh_gen = sampler.generation();
    assert_ne!(stale_gen, fresh_gen);

    let mut usage = Usage::default();
    usage.resident = Some(123_456);
    let stale_sample = MemorySample { at: rune::time::now(), usage, heap_live_bytes: Some(1) };
    // Stale read from before unsubscribe must be ignored.
    sampler.complete_read_for_test(stale_gen, stale_sample);
    assert_eq!(sampler.latest(), None);

    // Matching generation is accepted.
    sampler.complete_read_for_test(fresh_gen, stale_sample);
    assert_eq!(sampler.latest(), Some(stale_sample));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn stale_worker_exit_guard_preserves_newer_worker_state_and_current_resets() {
    use crate::process::native::WorkerState;

    let sampler = ProcessSampler::default();
    assert_eq!(sampler.worker_state_for_test(), WorkerState::Stopped);

    // Spawn worker A and hold its exit guard past the point where it transitions to Stopped.
    let lease_a = sampler.subscribe();
    let Some(gen_a) = sampler.step_request_for_test() else {
        panic!("initial request must spawn worker A");
    };
    assert_eq!(sampler.worker_state_for_test(), WorkerState::Requested);
    let guard_a = sampler.exit_guard_for_test(gen_a);
    let read_gen_a = sampler.generation();
    sampler.set_worker_state_for_test(WorkerState::Reading { queued: false });

    // Last lease drops and worker A marks itself Stopped via complete_read before guard_a drops.
    drop(lease_a);
    let sample = MemorySample {
        at: rune::time::now(),
        usage: Usage::default(),
        heap_live_bytes: None,
    };
    sampler.complete_read_for_test(read_gen_a, sample);
    assert_eq!(sampler.worker_state_for_test(), WorkerState::Stopped);

    // UI re-subscribes and spawns worker B in the gap before worker A's guard runs Drop.
    let lease_b = sampler.subscribe();
    let Some(gen_b) = sampler.step_request_for_test() else {
        panic!("re-subscribe request must spawn worker B");
    };
    assert_eq!(gen_b, gen_a.wrapping_add(1));
    assert_eq!(sampler.worker_state_for_test(), WorkerState::Requested);
    let guard_b = sampler.exit_guard_for_test(gen_b);

    // Dropping stale guard_a must leave worker B's Requested state intact and prevent a 3rd spawn.
    drop(guard_a);
    assert_eq!(sampler.worker_state_for_test(), WorkerState::Requested);
    assert_eq!(sampler.step_request_for_test(), None);

    // Stale worker guards must also leave Reading (unqueued/queued) and Idle states untouched.
    sampler.set_worker_state_for_test(WorkerState::Reading { queued: false });
    drop(sampler.exit_guard_for_test(gen_a));
    assert_eq!(sampler.worker_state_for_test(), WorkerState::Reading { queued: false });
    assert_eq!(sampler.step_request_for_test(), None);
    assert_eq!(sampler.worker_state_for_test(), WorkerState::Reading { queued: true });
    drop(sampler.exit_guard_for_test(gen_a));
    assert_eq!(sampler.worker_state_for_test(), WorkerState::Reading { queued: true });
    sampler.set_worker_state_for_test(WorkerState::Idle);
    drop(sampler.exit_guard_for_test(gen_a));
    assert_eq!(sampler.worker_state_for_test(), WorkerState::Idle);

    // Current worker B's guard still resets to Stopped even after a subscriber generation bump.
    sampler.set_worker_state_for_test(WorkerState::Reading { queued: false });
    let prev_sub_gen = sampler.generation();
    drop(lease_b);
    let _lease_c = sampler.subscribe();
    assert_ne!(sampler.generation(), prev_sub_gen);
    drop(guard_b);
    assert_eq!(sampler.worker_state_for_test(), WorkerState::Stopped);

    // Subsequent request spawns a fresh worker C with the next monotonic generation.
    let Some(gen_c) = sampler.step_request_for_test() else {
        panic!("request after current worker exit must spawn worker C");
    };
    assert_eq!(gen_c, gen_b.wrapping_add(1));
    assert_eq!(sampler.worker_state_for_test(), WorkerState::Requested);
    drop(sampler.exit_guard_for_test(gen_c));
    assert_eq!(sampler.worker_state_for_test(), WorkerState::Stopped);
}

#[test]
fn record_cache_is_noop_while_hidden() {
    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    let now = rune::time::now();
    // Hidden by default: record_cache must be ignored.
    mon.record_cache(0, CacheCounts::new(50, 5));
    assert_eq!(mon.snapshot(now).app_cache(0), CacheCounts::default());

    mon.set_visible(true);
    mon.record_cache(0, CacheCounts::new(50, 5));
    assert_eq!(mon.snapshot(now).app_cache(0), CacheCounts::new(50, 5));
}

#[test]
fn latest_frame_tracks_drawn_samples_wraps_and_clears() {
    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    mon.set_visible(true);
    let base = rune::time::now();
    assert_eq!(mon.latest_frame(), None);

    // Non-drawn outcomes do not push into the live plot ring.
    mon.observe_encoded_parts(t(base, 1_000), 1, FrameOutcome::Unchanged, None, None, None, None);
    assert_eq!(mon.latest_frame(), None);

    // Push past PLOT_CAPACITY (180) to verify ring wraparound.
    for seq in 0u64..185 {
        mon.observe_encoded_parts(
            t(base, (seq + 2) * 1_000),
            seq,
            FrameOutcome::Drawn,
            Some(1.0 + seq as f64 * 0.01),
            Some(0.5),
            None,
            None,
        );
        let latest = mon.latest_frame().expect("latest drawn sample");
        assert_eq!(latest.seq, seq);
    }
    // Non-drawn outcome leaves latest_frame pointing to the last Drawn sample.
    mon.observe_encoded_parts(t(base, 200_000), 999, FrameOutcome::Skipped, None, None, None, None);
    assert_eq!(mon.latest_frame().map(|s| s.seq), Some(184));

    // Control::Clear resets latest_frame to None.
    mon.control(Control::Clear, t(base, 201_000));
    assert_eq!(mon.latest_frame(), None);
}

#[test]
fn stage_times_100b_saturation_and_roundtrip_parity() {
    assert_eq!(std::mem::size_of::<StageTimes>(), 100);

    let mut st = StageTimes::default();
    st.add_stage(FrameStage::View, Duration::from_nanos(123_456));
    st.add_stage(FrameStage::Layout, Duration::from_nanos(987_654));
    st.add_stage(FrameStage::Present, Duration::from_micros(2_500));
    st.add_stage(FrameStage::Acquire, Duration::from_micros(400));
    assert_eq!(st.get(FrameStage::View), Duration::from_nanos(123_456));
    assert_eq!(st.get(FrameStage::Layout), Duration::from_nanos(987_654));
    assert_eq!(st.pacing_calls(), Duration::from_micros(2_900));
    assert_eq!(st.largest_non_pacing_stage(), Some(FrameStage::Layout));
    assert_eq!(st.group(StageGroup::View), Duration::from_nanos(123_456));
    assert_eq!(st.group(StageGroup::Pacing), Duration::from_micros(2_900));
    assert_eq!(st.largest_in(StageGroup::Pacing), Some(FrameStage::Present));
    let collected: Vec<_> = st.iter().collect();
    assert_eq!(collected.len(), 4);

    // Saturates cleanly at u32::MAX ns (~4.295 s) on single oversized adds and cumulative adds.
    let sat = Duration::from_nanos(u64::from(u32::MAX));
    st.add_stage(FrameStage::Paint, Duration::from_secs(10));
    assert_eq!(st.get(FrameStage::Paint), sat);
    st.add_stage(FrameStage::Encode, Duration::from_secs(3));
    st.add_stage(FrameStage::Encode, Duration::from_secs(3));
    assert_eq!(st.get(FrameStage::Encode), sat);
    assert_eq!(st.largest_non_pacing_stage(), Some(FrameStage::Paint));

    // StatsWindow input_to_frame packs Option<Duration> as u32 ns with u32::MAX sentinel without
    // colliding when an oversized Some(Duration) saturates at u32::MAX - 1.
    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    mon.set_visible(true);
    let base = rune::time::now();
    mon.observe_encoded_parts(t(base, 1_000), 1, FrameOutcome::Drawn, Some(1.0), Some(0.5), None, None);
    assert_eq!(mon.input_to_frame_p95(), None);
    mon.observe_encoded_parts(
        t(base, 2_000),
        2,
        FrameOutcome::Drawn,
        Some(1.0),
        Some(0.5),
        Some(Duration::from_secs(10)),
        None,
    );
    assert_eq!(
        mon.input_to_frame_p95(),
        Some(Duration::from_nanos(u64::from(u32::MAX - 1)))
    );
}

#[test]
fn input_motion_and_a11y_stages_group_under_host_and_nest_text_without_double_count() {
    assert_eq!(EXPORT_STAGE_COUNT, 25);
    assert_eq!(STAGE_NAMES[17], "input");
    assert_eq!(STAGE_NAMES[18], "motion");
    assert_eq!(STAGE_NAMES[19], "a11y");
    assert_eq!(STAGE_NAMES[20], "poll");
    assert_eq!(STAGE_NAMES[21], "damage");
    assert_eq!(STAGE_NAMES[22], "occlude");
    assert_eq!(STAGE_NAMES[23], "layers");
    assert_eq!(STAGE_NAMES[24], "other");
    assert_eq!(default_stage_group(FrameStage::Input), StageGroup::Host);
    assert_eq!(default_stage_group(FrameStage::Motion), StageGroup::Host);
    assert_eq!(default_stage_group(FrameStage::A11y), StageGroup::Host);

    let mut reducer = crate::stages::AttemptReducer::default();
    let base = rune::time::now();
    // Redraw (0..5000 us)
    //   Runtime (100..4900 us)
    //     Input (200..1500 us)
    //       Text (400..1000 us) -> 600 us exclusive Text; 700 us exclusive Input
    //     Motion (2000..4500 us)
    //       Text (2100..2600 us) -> 500 us exclusive Text
    //       Paint (3000..4000 us) -> 1000 us exclusive Paint; 1000 us exclusive Motion
    let events = [
        (0, FrameStage::Redraw, StageBoundary::Begin),
        (100, FrameStage::Runtime, StageBoundary::Begin),
        (200, FrameStage::Input, StageBoundary::Begin),
        (400, FrameStage::Text, StageBoundary::Begin),
        (1_000, FrameStage::Text, StageBoundary::End),
        (1_500, FrameStage::Input, StageBoundary::End),
        (2_000, FrameStage::Motion, StageBoundary::Begin),
        (2_100, FrameStage::Text, StageBoundary::Begin),
        (2_600, FrameStage::Text, StageBoundary::End),
        (3_000, FrameStage::Paint, StageBoundary::Begin),
        (4_000, FrameStage::Paint, StageBoundary::End),
        (4_500, FrameStage::Motion, StageBoundary::End),
        (4_900, FrameStage::Runtime, StageBoundary::End),
        (5_000, FrameStage::Redraw, StageBoundary::End),
    ];
    for (us, stage, boundary) in events {
        reducer.on_stage_parts(t(base, us), stage, boundary, Some(7));
    }
    let (stages, _, _) = reducer.take_for_encoded(7);
    let stages = stages.expect("balanced nested Input/Motion/Text attempt");
    assert_eq!(stages.get(FrameStage::Redraw), Duration::from_micros(200));
    assert_eq!(stages.get(FrameStage::Runtime), Duration::from_micros(1_000));
    assert_eq!(stages.get(FrameStage::Input), Duration::from_micros(700));
    assert_eq!(stages.get(FrameStage::Motion), Duration::from_micros(1_000));
    assert_eq!(stages.get(FrameStage::Text), Duration::from_micros(1_100));
    assert_eq!(stages.get(FrameStage::Paint), Duration::from_micros(1_000));
    assert_eq!(stages.group(StageGroup::Host), Duration::from_micros(2_900));
    assert_eq!(stages.total_exclusive_nanos(), 5_000_000);

    // FrameStage::A11y records under StageGroup::Host and reports pretty label "A11y".
    let mut a11y_reducer = crate::stages::AttemptReducer::default();
    a11y_reducer.on_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(8));
    a11y_reducer.on_stage_parts(t(base, 100), FrameStage::A11y, StageBoundary::Begin, Some(8));
    a11y_reducer.on_stage_parts(t(base, 850), FrameStage::A11y, StageBoundary::End, Some(8));
    a11y_reducer.on_stage_parts(t(base, 1_000), FrameStage::Redraw, StageBoundary::End, Some(8));
    let (a11y_stages, _, _) = a11y_reducer.take_for_encoded(8);
    let a11y_stages = a11y_stages.expect("balanced A11y attempt");
    assert_eq!(a11y_stages.get(FrameStage::A11y), Duration::from_micros(750));
    assert_eq!(a11y_stages.get(FrameStage::Redraw), Duration::from_micros(250));
    assert_eq!(a11y_stages.group(StageGroup::Host), Duration::from_micros(1_000));
    assert_eq!(a11y_stages.largest_non_pacing_stage(), Some(FrameStage::A11y));
}

#[test]
fn post_frame_a11y_stage_records_in_monitor_snapshots_and_export_ring() {
    let base = rune::time::now();
    let mut mon = WindowMonitor::new(MonitorConfig {
        work_budget: Duration::from_millis(5),
        export_capacity: 16,
        ..Default::default()
    })
    .unwrap();
    mon.set_visible(true);
    mon.set_export_recording(true);

    // Frame 1: Redraw + Layout closes and emits Encoded(1), THEN Host::a11y_turn emits
    // FrameStage::A11y with seq = Some(1) (matching frame_reports.last_seq()).
    mon.observe_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(1));
    mon.observe_stage_parts(t(base, 100), FrameStage::Layout, StageBoundary::Begin, Some(1));
    mon.observe_stage_parts(t(base, 1_100), FrameStage::Layout, StageBoundary::End, Some(1));
    mon.observe_stage_parts(t(base, 1_200), FrameStage::Redraw, StageBoundary::End, Some(1));
    mon.observe_encoded_parts(
        t(base, 1_250),
        1,
        FrameOutcome::Drawn,
        Some(4.0),
        Some(2.0),
        None,
        None,
    );
    mon.observe_stage_parts(t(base, 1_300), FrameStage::A11y, StageBoundary::Begin, Some(1));
    mon.observe_stage_parts(t(base, 4_800), FrameStage::A11y, StageBoundary::End, Some(1));

    let latest1 = mon.latest_frame().expect("frame 1 recorded");
    let snap1 = mon.snapshot(t(base, 5_000));
    let st1 = latest1.stages.expect("frame 1 has StageTimes");
    assert_eq!(st1.get(FrameStage::A11y), Duration::from_micros(3_500));
    assert_eq!(st1.get(FrameStage::Layout), Duration::from_micros(1_000));
    assert_eq!(
        snap1.mean_stages().expect("mean stages").get(FrameStage::A11y),
        Duration::from_micros(3_500)
    );
    assert_eq!(snap1.dominant_breach_stage(), Some(FrameStage::A11y));

    // Frame 2: post-frame A11y emitted with seq = None also attaches to the latest drawn frame.
    mon.observe_stage_parts(t(base, 10_000), FrameStage::Redraw, StageBoundary::Begin, Some(2));
    mon.observe_stage_parts(t(base, 10_500), FrameStage::Redraw, StageBoundary::End, Some(2));
    mon.observe_encoded_parts(
        t(base, 10_550),
        2,
        FrameOutcome::Drawn,
        Some(1.0),
        Some(0.5),
        None,
        None,
    );
    mon.observe_stage_parts(t(base, 10_600), FrameStage::A11y, StageBoundary::Begin, None);
    mon.observe_stage_parts(t(base, 12_100), FrameStage::A11y, StageBoundary::End, None);

    let latest2 = mon.latest_frame().expect("frame 2 recorded");
    let snap2 = mon.snapshot(t(base, 13_000));
    assert_eq!(
        latest2.stages.expect("frame 2 stages").get(FrameStage::A11y),
        Duration::from_micros(1_500)
    );
    assert_eq!(
        snap2.mean_stages().expect("mean stages").get(FrameStage::A11y),
        Duration::from_micros(2_500)
    );

    let export = mon.capture_export_at(
        t(base, 13_000),
        crate::ExportMeta::default(),
        None,
        "active",
    );
    let a11y_idx = crate::stages::stage_index(FrameStage::A11y).expect("a11y index");
    assert_eq!(export.frames.len(), 2);
    assert_eq!(export.frames[0].stage_us(a11y_idx), 3_500);
    assert_eq!(export.frames[1].stage_us(a11y_idx), 1_500);
}

#[test]
fn post_frame_a11y_accounts_in_frame_work_max_ms_and_breach() {
    let base = rune::time::now();
    let mut mon = WindowMonitor::new(MonitorConfig {
        work_budget: Duration::from_millis(5),
        export_capacity: 16,
        ..Default::default()
    })
    .unwrap();
    mon.set_visible(true);
    mon.set_export_recording(true);

    // Frame 1: calm update+encode (1.5 ms < 5.0 ms budget), followed by a 55.0 ms post-frame A11y
    // stall on the same frame sequence.
    mon.observe_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(1));
    mon.observe_stage_parts(t(base, 100), FrameStage::Layout, StageBoundary::Begin, Some(1));
    mon.observe_stage_parts(t(base, 900), FrameStage::Layout, StageBoundary::End, Some(1));
    mon.observe_stage_parts(t(base, 1_500), FrameStage::Redraw, StageBoundary::End, Some(1));
    mon.observe_encoded_parts(
        t(base, 1_550),
        1,
        FrameOutcome::Drawn,
        Some(1.0),
        Some(0.5),
        None,
        None,
    );
    assert_eq!(mon.snapshot(t(base, 1_600)).latency().breaches(), 0);
    assert_eq!(mon.snapshot(t(base, 1_600)).recent_breaches().count(), 0);

    mon.observe_stage_parts(t(base, 2_000), FrameStage::A11y, StageBoundary::Begin, Some(1));
    mon.observe_stage_parts(t(base, 57_000), FrameStage::A11y, StageBoundary::End, Some(1));

    let expected_work = Duration::from_micros(56_500);
    let latest = mon.latest_frame().expect("frame 1 recorded");
    let snap = mon.snapshot(t(base, 58_000));
    assert_eq!(latest.work, Some(expected_work));
    assert_eq!(
        latest.stages.expect("stages").get(FrameStage::A11y),
        Duration::from_millis(55),
    );
    assert_eq!(snap.latency().max(), Some(expected_work));
    assert_eq!(snap.latency().breaches(), 1);
    assert_eq!(snap.recent_breaches().count(), 1);
    assert_eq!(
        snap.held_peak().expect("held peak").work,
        Some(expected_work),
    );
    assert_eq!(snap.dominant_breach_stage(), Some(FrameStage::A11y));

    let export = mon.capture_export_at(
        t(base, 58_000),
        crate::ExportMeta::default(),
        None,
        "active",
    );
    let a11y_idx = crate::stages::stage_index(FrameStage::A11y).expect("a11y index");
    assert_eq!(export.rolling.max_us, Some(56_500));
    assert_eq!(export.rolling.breaches, 1);
    assert_eq!(export.frames.len(), 1);
    assert_eq!(export.frames[0].work_us(), Some(56_500));
    assert!(export.frames[0].is_breach());
    assert_eq!(export.frames[0].stage_us(a11y_idx), 55_000);

    // Armed trigger freezes on an A11y-induced breach and sets EXPORT_FLAG_TRIGGER_HIT.
    let mut armed = WindowMonitor::new(MonitorConfig {
        work_budget: Duration::from_millis(5),
        export_capacity: 16,
        ..Default::default()
    })
    .unwrap();
    armed.set_visible(true);
    armed.set_export_recording(true);
    armed.control(Control::Arm, t(base, 0));
    armed.observe_encoded_parts(t(base, 1_000), 1, FrameOutcome::Drawn, Some(1.0), Some(0.5), None, None);
    assert_eq!(armed.snapshot(t(base, 1_100)).capture(), Capture::ArmedTrigger);
    armed.observe_stage_parts(t(base, 2_000), FrameStage::A11y, StageBoundary::Begin, Some(1));
    armed.observe_stage_parts(t(base, 12_000), FrameStage::A11y, StageBoundary::End, Some(1));
    assert_eq!(armed.snapshot(t(base, 13_000)).capture(), Capture::Frozen);
    let armed_export = armed.capture_export_at(t(base, 13_000), crate::ExportMeta::default(), None, "active");
    assert_ne!(
        armed_export.frames[0].flags & crate::export_ring::EXPORT_FLAG_TRIGGER_HIT,
        0,
        "A11y-induced armed trigger breach must set EXPORT_FLAG_TRIGGER_HIT",
    );
}

#[test]
fn window_monitor_counts_retired_input_skips_pins_when_frozen_and_resets_on_clear() {
    use std::cell::RefCell;
    use std::rc::Rc;

    use rune::{FrameGate, FrameSkip};
    use rune_present::timing::encoded::FrameReports;
    use rune_present::timing::stage::{ObservationRegistration, ObservationSlot};

    let mon = Rc::new(RefCell::new(WindowMonitor::new(MonitorConfig::default()).unwrap()));
    mon.borrow_mut().set_visible(true);
    // Independent enabled gate so frozen-state deliveries still exercise `observe`'s guard.
    let gate = FrameGate::new(true);
    let sink = Rc::clone(&mon);
    let slot = ObservationSlot::new(ObservationRegistration {
        gate,
        hook: Box::new(move |ev| sink.borrow_mut().observe(ev)),
    });
    let mut reports = FrameReports::with_observability(None, false, Some(slot), Some("main"));
    let base = rune::time::now();
    let ms = |n: u64| base + Duration::from_millis(n);

    assert_eq!(mon.borrow().retired_input_skips(), RetiredInputSkipCounts::default());
    assert_eq!(mon.borrow().snapshot(base).retired_input_skips(), RetiredInputSkipCounts::default());
    assert_eq!(mon.borrow().snapshot(base).input_to_frame_p95(), None);

    // Timeout with no input (`Idle` and `LatchedNone { next: None }`) counts zero.
    reports.skipped(FrameSkip::Timeout);
    reports.latch_input();
    reports.skipped(FrameSkip::Timeout);
    assert_eq!(mon.borrow().retired_input_skips(), RetiredInputSkipCounts::default());

    // Pre-latch timeout (+1), latched + post-latch coalesced (+1), idle-latched post-latch (+1).
    reports.note_input_dispatch(ms(10));
    reports.skipped(FrameSkip::Timeout);
    reports.note_input_dispatch(ms(20));
    reports.latch_input();
    reports.note_input_dispatch(ms(24));
    reports.skipped(FrameSkip::Timeout);
    reports.latch_input();
    reports.note_input_dispatch(ms(30));
    reports.skipped(FrameSkip::Timeout);

    // Covered (+1), Surface (+1), empty Surface (+0), and Unchanged (+0).
    reports.note_input_dispatch(ms(40));
    reports.skipped(FrameSkip::Covered);
    reports.note_input_dispatch(ms(50));
    reports.skipped(FrameSkip::Surface);
    reports.skipped(FrameSkip::Surface);
    reports.note_input_dispatch(ms(60));
    reports.latch_input();
    reports.unchanged(None);

    // Buffered worker timeout does not increment and leaves pending UI input intact for the draw.
    reports.note_input_dispatch(ms(70));
    reports.skipped_buffered(FrameSkip::Timeout, ms(72), FrameExecPath::SkippedTimeout);
    reports.latch_input();
    reports.drawn(Some(ms(79)), None, ms(77), 1.0);

    let expected = RetiredInputSkipCounts { total: 5, timeout: 3, covered: 1, surface: 1, other: 0 };
    assert_eq!(mon.borrow().retired_input_skips(), expected);
    assert_eq!(mon.borrow().snapshot(ms(80)).retired_input_skips(), expected);
    assert_eq!(mon.borrow().input_to_frame_p95(), Some(Duration::from_millis(9)));
    assert_eq!(mon.borrow().snapshot(ms(80)).input_to_frame_p95(), Some(Duration::from_millis(9)));

    // Frozen capture pins counts even if observations still reach `observe`.
    mon.borrow_mut().control(Control::Freeze, ms(90));
    reports.note_input_dispatch(ms(95));
    reports.skipped(FrameSkip::Timeout);
    reports.note_input_dispatch(ms(100));
    reports.skipped(FrameSkip::Covered);
    assert_eq!(mon.borrow().retired_input_skips(), expected);
    assert_eq!(mon.borrow().snapshot(ms(110)).retired_input_skips(), expected);

    // Resuming preserves counts until `Control::Clear`, which resets them alongside p95.
    mon.borrow_mut().control(Control::Resume, ms(120));
    assert_eq!(mon.borrow().retired_input_skips(), expected);
    mon.borrow_mut().control(Control::Clear, ms(130));
    assert_eq!(mon.borrow().retired_input_skips(), RetiredInputSkipCounts::default());
    assert_eq!(mon.borrow().snapshot(ms(130)).retired_input_skips(), RetiredInputSkipCounts::default());
    assert_eq!(mon.borrow().input_to_frame_p95(), None);
}
