use std::collections::HashSet;
use std::time::Duration;

use rune::FrameOutcome;
use rune::time::Instant;

use super::*;
use crate::{Activity, Capture, Control, MemorySample, MonitorConfig, Usage};

fn at_ms(base: Instant, ms: u64) -> Instant {
    base + Duration::from_millis(ms)
}

fn mem_sample(at: Instant, resident_mb: u64, heap_mb: i64) -> MemorySample {
    let mut usage = Usage::default();
    usage.resident = Some(resident_mb * 1024 * 1024);
    usage.resident_peak = Some((resident_mb + 12) * 1024 * 1024);
    usage.anonymous_resident = Some(resident_mb.saturating_sub(16) * 1024 * 1024);
    usage.private_commit = Some((resident_mb + 20) * 1024 * 1024);
    MemorySample {
        at,
        usage,
        heap_live_bytes: Some(heap_mb * 1024 * 1024),
    }
}

fn push_drawn(panel: &PerfPanelState, at: Instant, seq: u64, work_ms: f64) {
    let obs = panel.observer();
    obs.observe_encoded_parts_for_test(
        at,
        seq,
        FrameOutcome::Drawn,
        Some(work_ms * 0.6),
        Some(work_ms * 0.4),
        None,
        None,
    );
}

// ---- Lifecycle, lease & zero-idle invariants ----------------------------------------------------

#[test]
fn hidden_panel_holds_zero_leases_gate_and_wakes() {
    let base = rune::time::now();
    let mut feed = PerfProcessFeed::manual();
    let mut panel = PerfPanelState::default();

    assert!(!panel.is_visible());
    assert!(!panel.has_active_lease());
    assert!(!panel.gate().enabled());
    assert_eq!(feed.active_leases(), 0);

    for step in 0..5u64 {
        let out =
            panel.poll_with_clock(&mut feed, at_ms(base, step * 500), step as f64 * 0.5, false);
        assert!(!out.changed);
        assert_eq!(out.wake_at, None);
        assert!(!out.cancel_wake);
        assert_eq!(feed.active_leases(), 0);
        assert!(!panel.gate().enabled());
    }
}

#[test]
fn drop_releases_lease_and_disables_gate() {
    let base = rune::time::now();
    let mut feed = PerfProcessFeed::manual();
    let gate;
    {
        let mut panel = PerfPanelState::default();
        gate = panel.gate();
        let _out = panel.show(&mut feed, base, 0.0);
        assert_eq!(feed.active_leases(), 1);
        assert!(gate.enabled());
    }
    assert_eq!(feed.active_leases(), 0);
    assert!(!gate.enabled());
}

#[test]
fn multi_window_lease_refcounting_and_freeze_release() {
    let base = rune::time::now();
    let mut feed = PerfProcessFeed::manual();
    let mut w1 = PerfPanelState::default();
    let mut w2 = PerfPanelState::default();

    assert_eq!(feed.active_leases(), 0);

    let _out = w1.show(&mut feed, base, 0.0);
    assert_eq!(feed.active_leases(), 1);
    assert!(w1.has_active_lease());
    assert!(!w2.has_active_lease());

    let _out = w2.show(&mut feed, at_ms(base, 50), 0.05);
    assert_eq!(feed.active_leases(), 2);
    assert!(w1.has_active_lease());
    assert!(w2.has_active_lease());

    // Closing W1 keeps the shared ProcessSampler lease held for W2.
    w1.close();
    assert_eq!(feed.active_leases(), 1);
    assert!(!w1.has_active_lease());
    assert!(w2.has_active_lease());

    // Freezing W2 drops the last active lease immediately.
    w2.control(Control::Freeze, at_ms(base, 100), &feed);
    assert_eq!(feed.active_leases(), 0);
    assert!(!w2.has_active_lease());
    assert!(!w2.gate().enabled());

    // Resuming W2 re-acquires its lease.
    w2.control(Control::Resume, at_ms(base, 150), &feed);
    assert_eq!(feed.active_leases(), 1);
    assert!(w2.has_active_lease());
    assert!(w2.gate().enabled());

    // Hiding W2 drops the final lease to 0 and clears cached sampler reading.
    w2.hide(Some(feed.history()));
    assert_eq!(feed.active_leases(), 0);
    assert!(feed.sampler().latest().is_none());
}

#[test]
fn warmup_to_steady_publication_and_trailing_flush_transitions() {
    let base = rune::time::now();
    let mut feed = PerfProcessFeed::manual();
    let mut panel = PerfPanelState::default();

    let open = panel.show(&mut feed, base, 0.0);
    assert!(open.changed);
    assert!(panel.is_warming());
    assert!(!panel.is_steady());
    let rev0 = panel.pub_rev();

    // New frame inside 250 ms warmup window arms a one-shot trailing flush instead of publishing immediately.
    push_drawn(&panel, at_ms(base, 50), 1, 2.0);
    let mid_warm = panel.poll_with_clock(&mut feed, at_ms(base, 50), 0.05, true);
    assert!(!mid_warm.changed);
    assert!(mid_warm.wake_at.is_some());
    assert!((mid_warm.wake_at.unwrap() - 0.25).abs() < 1e-3);
    assert_eq!(panel.pub_rev(), rev0);

    // At 250 ms warmup elapses -> publishes frame (still warming on native until first memory sample).
    let at_250 = panel.poll_with_clock(&mut feed, at_ms(base, 250), 0.25, true);
    assert!(at_250.changed);
    assert_eq!(panel.pub_rev(), rev0 + 1);
    #[cfg(not(target_arch = "wasm32"))]
    assert!(panel.is_warming());

    // Push OS memory sample and advance another 250 ms -> transitions to Steady!
    assert!(feed.push_sample(mem_sample(at_ms(base, 400), 128, 64)));
    let at_500 = panel.poll_with_clock(&mut feed, at_ms(base, 500), 0.50, true);
    assert!(at_500.changed);
    assert!(panel.is_steady());
    assert!(!panel.is_warming());
    let rev_steady = panel.pub_rev();

    // In Steady mode, a frame at +400 ms (< 1000 ms) does NOT publish immediately; arms 1.0 s trailing flush.
    push_drawn(&panel, at_ms(base, 900), 2, 2.2);
    let mid_steady = panel.poll_with_clock(&mut feed, at_ms(base, 900), 0.90, true);
    assert!(!mid_steady.changed);
    assert_eq!(panel.pub_rev(), rev_steady);
    assert!(mid_steady.wake_at.is_some());
    assert!((mid_steady.wake_at.unwrap() - 1.50).abs() < 1e-3);

    // At +1000 ms (t = 1500 ms) steady publish fires.
    let flush_steady = panel.poll_with_clock(&mut feed, at_ms(base, 1_500), 1.50, false);
    assert!(flush_steady.changed);
    assert_eq!(panel.pub_rev(), rev_steady + 1);

    // Clear resets frames -> re-enters Warming on next publish.
    panel.control(Control::Clear, at_ms(base, 1_600), &feed);
    let after_clear = panel.poll_with_clock(&mut feed, at_ms(base, 1_600), 1.60, true);
    assert!(after_clear.changed);
    assert!(panel.is_warming());
}

#[test]
fn on_rest_cancels_wake_without_scheduling_another() {
    let base = rune::time::now();
    let mut feed = PerfProcessFeed::manual();
    assert!(feed.push_sample(mem_sample(base, 120, 60)));
    let mut panel = PerfPanelState::default();
    let open = panel.show(&mut feed, base, 0.0);
    assert!(open.wake_at.is_some());
    push_drawn(&panel, at_ms(base, 300), 1, 1.5);
    let _out = panel.poll_with_clock(&mut feed, at_ms(base, 300), 0.3, true);
    assert!(matches!(
        panel.lifecycle(),
        PanelLifecycle::Visible {
            timer: IdleTimer::IdleSettle { .. },
            ..
        }
    ));

    panel.on_rest(at_ms(base, 10_300), None);
    if let PanelLifecycle::Visible {
        timer,
        control_sync,
        ..
    } = panel.lifecycle()
    {
        assert_eq!(*timer, IdleTimer::Quiet);
        assert_eq!(*control_sync, ControlSync::ActivityOnly);
    } else {
        panic!("expected visible lifecycle");
    }
}

#[test]
fn idle_settle_is_non_rearming_and_suppresses_self_only_draw() {
    let base = rune::time::now();
    let mut feed = PerfProcessFeed::manual();
    assert!(feed.push_sample(mem_sample(base, 128, 64)));
    let mut panel = PerfPanelState::default();
    let _out = panel.show(&mut feed, base, 0.0);

    // One real app frame transitions into steady state.
    push_drawn(&panel, at_ms(base, 300), 1, 2.0);
    let p1 = panel.poll_with_clock(&mut feed, at_ms(base, 300), 0.3, true);
    assert!(p1.changed);
    assert!(panel.is_steady());

    // Once the 2.15 s idle-settle timer fires with no new draws, activity settles to Idle,
    // timer clears to Quiet (non-rearming), and self-draw suppression arms (`app_changed = false`).
    let p_idle = panel.poll_with_clock(&mut feed, at_ms(base, 2_500), 2.5, false);
    assert!(p_idle.changed);
    assert_eq!(p_idle.wake_at, None);
    assert!(matches!(
        panel.lifecycle(),
        PanelLifecycle::Visible {
            timer: IdleTimer::Quiet,
            ..
        }
    ));
    let rev_idle = panel.pub_rev();

    // The unprompted self-draw (no input_to_frame, no trigger freeze) must not bump raw_gen.
    push_drawn(&panel, at_ms(base, 2_505), 2, 1.1);
    let p_after_self = panel.poll_with_clock(&mut feed, at_ms(base, 3_600), 3.6, false);
    assert!(!p_after_self.changed);
    assert_eq!(p_after_self.wake_at, None);
    assert_eq!(panel.pub_rev(), rev_idle);

    // A subsequent real draw (after the single-shot suppression was consumed) DOES publish.
    push_drawn(&panel, at_ms(base, 3_610), 3, 2.4);
    let p_real = panel.poll_with_clock(&mut feed, at_ms(base, 3_610), 3.61, true);
    assert!(p_real.changed);
    assert_eq!(panel.pub_rev(), rev_idle + 1);
}

#[test]
fn freeze_holds_ring_and_process_snapshot_immutable() {
    let base = rune::time::now();
    let mut feed = PerfProcessFeed::manual();
    assert!(feed.push_sample(mem_sample(base, 100, 50)));
    let mut panel = PerfPanelState::default();
    let _out = panel.show(&mut feed, base, 0.0);

    push_drawn(&panel, at_ms(base, 10), 1, 1.8);
    push_drawn(&panel, at_ms(base, 20), 2, 3.1);
    let _out = panel.poll_with_clock(&mut feed, at_ms(base, 300), 0.3, true);

    panel.control(Control::Freeze, at_ms(base, 350), &feed);
    let _out = panel.poll_with_clock(&mut feed, at_ms(base, 350), 0.35, true);
    assert!(panel.is_frozen());
    assert_eq!(feed.active_leases(), 0);

    let frozen_bars = panel.live_ring_bars();
    let frozen_snap = panel.snapshot().unwrap();
    assert_eq!(frozen_bars.len(), 2);
    assert_eq!(
        frozen_snap.process.latest().unwrap().resident_bytes,
        Some(100 * 1024 * 1024)
    );

    // Feed new frames and a much larger memory sample while frozen: neither mutates displayed data.
    push_drawn(&panel, at_ms(base, 400), 3, 25.0);
    push_drawn(&panel, at_ms(base, 420), 4, 30.0);
    assert!(feed.push_sample(mem_sample(at_ms(base, 1_500), 260, 140)));
    let poll_frozen = panel.poll_with_clock(&mut feed, at_ms(base, 2_000), 2.0, true);
    assert!(!poll_frozen.changed);
    assert_eq!(panel.live_ring_bars(), frozen_bars);
    assert_eq!(
        panel
            .snapshot()
            .unwrap()
            .process
            .latest()
            .unwrap()
            .resident_bytes,
        Some(100 * 1024 * 1024)
    );

    // Resume re-acquires lease and accepts new frames and updated process memory.
    panel.control(Control::Resume, at_ms(base, 2_100), &feed);
    assert!(!panel.is_frozen());
    assert_eq!(feed.active_leases(), 1);
    push_drawn(&panel, at_ms(base, 2_120), 5, 2.5);
    let poll_resumed = panel.poll_with_clock(&mut feed, at_ms(base, 2_150), 2.15, true);
    assert!(poll_resumed.changed);
    assert_eq!(panel.live_ring_bars().len(), 3);
    assert_eq!(
        panel
            .snapshot()
            .unwrap()
            .process
            .latest()
            .unwrap()
            .resident_bytes,
        Some(260 * 1024 * 1024)
    );
}

#[test]
fn armed_trigger_freezes_on_breach_and_drops_lease() {
    let base = rune::time::now();
    let mut feed = PerfProcessFeed::manual();
    let mut panel = PerfPanelState::new(MonitorConfig {
        work_budget: Duration::from_millis(5),
        minimum_samples: 5,
        ..Default::default()
    })
    .unwrap();
    let _out = panel.show(&mut feed, base, 0.0);
    panel.control(Control::Arm, at_ms(base, 10), &feed);
    assert_eq!(feed.active_leases(), 1);

    // Sub-budget frame stays armed.
    push_drawn(&panel, at_ms(base, 20), 1, 3.0);
    assert!(!panel.is_frozen());

    // Breach frame auto-freezes monitor; next poll drops lease and publishes immediately.
    push_drawn(&panel, at_ms(base, 30), 2, 6.5);
    assert!(panel.is_frozen());
    let out = panel.poll_with_clock(&mut feed, at_ms(base, 35), 0.035, true);
    assert!(out.changed);
    assert_eq!(feed.active_leases(), 0);
    assert_eq!(panel.snapshot().unwrap().window.capture, Capture::Frozen);
}

// ---- Ring, ceiling hysteresis, layout & formatting ----------------------------------------------

#[test]
fn ceil_state_rises_immediately_and_holds_down_for_hysteresis() {
    let base = rune::time::now();
    let mut ceil = CeilState::new(5.0);
    assert_eq!(ceil.rung_ms(), 8.0);

    // Upward spike commits immediately.
    step_ceil(
        &mut ceil,
        CeilEvent::Sample {
            raw_rung: 32.0,
            now: at_ms(base, 100),
        },
    );
    assert_eq!(ceil.rung_ms(), 32.0);

    // Lower reading enters HoldingDown and keeps 32.0 ms until CEIL_HOLD_DOWN expires.
    step_ceil(
        &mut ceil,
        CeilEvent::Sample {
            raw_rung: 8.0,
            now: at_ms(base, 200),
        },
    );
    assert_eq!(ceil.rung_ms(), 32.0);
    step_ceil(
        &mut ceil,
        CeilEvent::Sample {
            raw_rung: 8.0,
            now: at_ms(base, 1_999),
        },
    );
    assert_eq!(ceil.rung_ms(), 32.0);

    // At 200 + 1800 = 2000 ms it steps down.
    step_ceil(
        &mut ceil,
        CeilEvent::Sample {
            raw_rung: 8.0,
            now: at_ms(base, 2_000),
        },
    );
    assert_eq!(ceil.rung_ms(), 8.0);

    // Clear resets immediately.
    step_ceil(
        &mut ceil,
        CeilEvent::Sample {
            raw_rung: 48.0,
            now: at_ms(base, 2_100),
        },
    );
    step_ceil(&mut ceil, CeilEvent::Frozen);
    assert_eq!(ceil.rung_ms(), 48.0);
    step_ceil(&mut ceil, CeilEvent::Clear { base_ceil: 8.0 });
    assert_eq!(ceil.rung_ms(), 8.0);
}

#[test]
fn live_ring_wraps_cleanly_and_collapses_collinear_points() {
    let mut ring = LiveRing::new();
    assert!(ring.is_empty());
    for i in 0..(PLOT_CAPACITY + 25) {
        ring.push(LiveBar {
            work_ms: (i as f32) * 0.1,
            p995_ms: 2.0,
            alloc_bytes: Some((i as u64) * 100),
        });
    }
    assert_eq!(ring.len(), PLOT_CAPACITY);
    assert!((ring.get_oldest(0).unwrap().work_ms - 2.5).abs() < 1e-4);
    assert_eq!(ring.get_oldest(PLOT_CAPACITY), None);
    let tail: Vec<_> = ring.iter_tail(3).collect();
    assert_eq!(tail.len(), 3);
    assert_eq!(ring.max_alloc_bytes(), ((PLOT_CAPACITY + 24) as u64) * 100);

    let grid = PixelGrid::for_span(300.0, 2.0);
    assert!((1..=PLOT_CAPACITY).contains(&grid.visible));
    assert!(grid.slot_pos(0, 10) < grid.slot_pos(9, 10));

    let mut pts = Vec::new();
    push_collinear_pt(&mut pts, 0.0, 10.0);
    push_collinear_pt(&mut pts, 5.0, 10.0);
    push_collinear_pt(&mut pts, 12.0, 10.0);
    push_collinear_pt(&mut pts, 18.0, 4.0);
    assert_eq!(pts, vec![[0.0, 10.0], [12.0, 10.0], [18.0, 4.0]]);
}

#[test]
fn layout_cycle_and_toggles_cover_all_four_variants() {
    let l = PerfLayout::default();
    assert_eq!(l, PerfLayout::BottomTape);
    assert!(l.is_bottom() && l.is_compact());
    assert_eq!(l.next(), PerfLayout::BottomFull);
    assert_eq!(l.next().next(), PerfLayout::RightTape);
    assert_eq!(l.next().next().next(), PerfLayout::RightFull);
    assert_eq!(l.next().next().next().next(), PerfLayout::BottomTape);

    assert_eq!(
        PerfLayout::BottomTape.toggle_compact(),
        PerfLayout::BottomFull
    );
    assert_eq!(
        PerfLayout::BottomFull.toggle_compact(),
        PerfLayout::BottomTape
    );
    assert_eq!(
        PerfLayout::RightTape.toggle_compact(),
        PerfLayout::RightFull
    );
    assert_eq!(
        PerfLayout::RightFull.toggle_compact(),
        PerfLayout::RightTape
    );

    assert_eq!(PerfLayout::BottomTape.toggle_edge(), PerfLayout::RightTape);
    assert_eq!(PerfLayout::BottomFull.toggle_edge(), PerfLayout::RightFull);
    assert_eq!(PerfLayout::RightTape.toggle_edge(), PerfLayout::BottomTape);
    assert_eq!(PerfLayout::RightFull.toggle_edge(), PerfLayout::BottomFull);
}

#[test]
fn formatting_guards_and_apples_to_apples_memory_pairing() {
    assert_eq!(format_1(Some(-0.001)), "0.0");
    assert_eq!(format_2(Some(-0.0001)), "0.00");
    assert_eq!(format_signed_rate(Some(-0.01), false), "0.0 MB/s");
    assert_eq!(format_signed_rate(Some(1.25), true), "+1.25 MB/s");
    // Sub-budget value in [4.95, 5.0) must NEVER round up to "5.0".
    let near_budget = BinMetrics {
        lower_ms: 4.96,
        upper_exclusive_ms: Some(5.0),
    };
    assert_eq!(format_bin_short(Some(near_budget), 5.0), "4.96");

    let mac = MemoryPoint {
        footprint_bytes: Some(150 * 1024 * 1024),
        footprint_peak_bytes: Some(180 * 1024 * 1024),
        resident_bytes: Some(210 * 1024 * 1024),
        resident_peak_bytes: Some(250 * 1024 * 1024),
        heap_live_bytes: Some(75 * 1024 * 1024),
        ..MemoryPoint::default()
    };
    let pm_mac = primary_memory(&mac, false);
    assert_eq!(pm_mac.kind, PrimaryMemoryKind::Footprint);
    assert_eq!(pm_mac.peak_bytes, Some(180 * 1024 * 1024));
    assert_eq!(memory_breakdown(&pm_mac).unwrap().heap_pct, 50);

    let win = MemoryPoint {
        resident_bytes: Some(160 * 1024 * 1024),
        resident_peak_bytes: Some(200 * 1024 * 1024),
        anonymous_resident_bytes: Some(120 * 1024 * 1024),
        private_commit_bytes: Some(140 * 1024 * 1024),
        heap_live_bytes: Some(60 * 1024 * 1024),
        ..MemoryPoint::default()
    };
    let pm_win = primary_memory(&win, true);
    assert_eq!(pm_win.kind, PrimaryMemoryKind::PrivateWs);
    assert_eq!(pm_win.bytes, Some(120 * 1024 * 1024));
    assert_eq!(pm_win.shared_bytes, Some(40 * 1024 * 1024));

    let pm_linux = primary_memory(&win, false);
    assert_eq!(pm_linux.kind, PrimaryMemoryKind::Rss);
    assert_eq!(pm_linux.secondary_label, "Commit");
    // Linux RSS exposes shared resident memory as RSS - RssAnon, exactly like Windows' pairing.
    assert_eq!(pm_linux.shared_bytes, Some(40 * 1024 * 1024));
    // An RssAnon larger than RSS can never underflow into a bogus shared figure.
    let paged = MemoryPoint {
        resident_bytes: Some(100 * 1024 * 1024),
        anonymous_resident_bytes: Some(120 * 1024 * 1024),
        ..MemoryPoint::default()
    };
    assert_eq!(primary_memory(&paged, false).shared_bytes, None);
    // macOS keeps its footprint pairing and never derives a shared figure.
    assert_eq!(pm_mac.shared_bytes, None);
    // Windows Private WS pairing is unchanged.
    assert_eq!(pm_win.commit_bytes, Some(140 * 1024 * 1024));
}

#[test]
fn freeze_cancels_timer_close_drops_history_and_hide_reports_change() {
    let base = rune::time::now();
    let mut feed = PerfProcessFeed::manual();
    assert!(feed.push_sample(mem_sample(base, 110, 55)));
    let mut panel = PerfPanelState::default();

    // Hiding an already-hidden panel reports changed = false.
    let noop_hide = panel.set_visible(false, &mut feed, base, 0.0);
    assert!(!noop_hide.changed);

    let open = panel.show(&mut feed, base, 0.0);
    assert!(open.changed && open.wake_at.is_some());

    // Freezing directly cancels the armed IdleTimer without waiting for the next poll.
    panel.control(Control::Freeze, at_ms(base, 50), &feed);
    assert!(matches!(
        panel.lifecycle(),
        PanelLifecycle::Visible {
            capture_lease: CaptureLease::Frozen {
                retained_history: Some(_),
                ..
            },
            timer: IdleTimer::Quiet,
            ..
        }
    ));

    // PerfAction::Close clears retained history immediately (does not keep cloned ProcessHistory).
    assert_eq!(
        panel.apply_action(PerfAction::Close, at_ms(base, 60), &feed),
        None
    );
    assert!(matches!(
        panel.lifecycle(),
        PanelLifecycle::Hidden {
            retained_history: None,
            ..
        }
    ));
    assert_eq!(feed.active_leases(), 0);

    // PerfAction (and Control) implement Hash.
    let mut set = HashSet::new();
    set.insert(PerfAction::Control(Control::Freeze));
    set.insert(PerfAction::Close);
    assert_eq!(set.len(), 2);
}

#[test]
fn defensive_math_formatting_ceil_bypass_and_phantom_wake_edge() {
    let base = rune::time::now();

    // Negative zero and sub-budget values in [4.995, 5.0) never round to "5.00" or "-0.0".
    assert_eq!(
        format_bin_short(
            Some(BinMetrics {
                lower_ms: -0.0,
                upper_exclusive_ms: Some(0.05)
            }),
            5.0
        ),
        "0.0"
    );
    assert_eq!(
        format_bin_short(
            Some(BinMetrics {
                lower_ms: 4.996,
                upper_exclusive_ms: Some(5.0)
            }),
            5.0
        ),
        "4.99"
    );
    assert_eq!(format_rest_drop_mb(0), "0 MB");
    assert_eq!(format_rest_drop_mb(4), "-4 MB");
    assert_eq!(format_rest_drop_mb(-3), "+3 MB");

    // Non-finite / non-positive inputs stay bounded and finite.
    assert!(base_ceil_for_budget(f32::MAX).is_finite());
    let mut ceil = CeilState::new(5.0);
    for bad in [f32::NAN, f32::INFINITY, -4.0, 0.0] {
        step_ceil(
            &mut ceil,
            CeilEvent::Sample {
                raw_rung: bad,
                now: at_ms(base, 10),
            },
        );
        assert_eq!(ceil.rung_ms(), 8.0);
    }
    step_ceil(
        &mut ceil,
        CeilEvent::Clear {
            base_ceil: f32::NAN,
        },
    );
    assert_eq!(ceil.rung_ms(), BASE_CEIL_MS);
    let bad_grid = PixelGrid::for_span(f32::NAN, f32::INFINITY);
    assert!(bad_grid.span_px.is_finite() && bad_grid.bar_pt.is_finite());

    // Unprompted ceiling spike bypasses single-shot self-draw suppression so axis labels sync.
    let mut feed = PerfProcessFeed::manual();
    assert!(feed.push_sample(mem_sample(base, 128, 64)));
    let mut panel = PerfPanelState::default();
    let _out = panel.show(&mut feed, base, 0.0);
    push_drawn(&panel, at_ms(base, 300), 1, 2.0);
    let _out = panel.poll_with_clock(&mut feed, at_ms(base, 300), 0.3, true);
    let idle = panel.poll_with_clock(&mut feed, at_ms(base, 2_500), 2.5, false);
    assert!(idle.changed);
    // Arms self-draw suppression, then push an unprompted 20 ms spike (raises ceil 8 -> 24 ms).
    push_drawn(&panel, at_ms(base, 2_505), 2, 20.0);
    let spike_out = panel.poll_with_clock(&mut feed, at_ms(base, 2_510), 2.51, false);
    assert!(spike_out.changed);
    assert!(panel.ceil_ms() > 8.0);

    // Steady 1 Hz draws + >= 10 Hz unchanged wakes stay PhantomWake at the 1.75 s 8-bucket edge.
    let mut mon = crate::WindowMonitor::new(MonitorConfig::default()).unwrap();
    mon.set_visible(true);
    mon.observe_encoded_parts(
        at_ms(base, 0),
        0,
        FrameOutcome::Unchanged,
        None,
        None,
        None,
        None,
    );
    mon.observe_encoded_parts(
        at_ms(base, 500),
        1,
        FrameOutcome::Drawn,
        Some(1.0),
        Some(0.5),
        None,
        None,
    );
    mon.observe_encoded_parts(
        at_ms(base, 1_500),
        2,
        FrameOutcome::Drawn,
        Some(1.0),
        Some(0.5),
        None,
        None,
    );
    for i in 0..=25u64 {
        mon.observe_encoded_parts(
            at_ms(base, 1_000 + i * 50),
            10 + i,
            FrameOutcome::Unchanged,
            None,
            None,
            None,
            None,
        );
    }
    assert!(matches!(
        mon.snapshot(at_ms(base, 2_250)).activity(),
        Activity::PhantomWake { .. }
    ));
}

#[test]
fn responsive_auto_tape_collapse_and_bottom_full_height_cap() {
    // Unspecified / invalid heights preserve the 166 pt default.
    for h in [
        None,
        Some(0.0),
        Some(-10.0),
        Some(f32::NAN),
        Some(f32::INFINITY),
    ] {
        assert_eq!(bottom_full_height(h), BOTTOM_FULL_HEIGHT);
    }
    // 48% cap clamped to [156, 166] pt.
    assert_eq!(bottom_full_height(Some(300.0)), BOTTOM_FULL_MIN_HEIGHT);
    assert_eq!(bottom_full_height(Some(325.0)), 156.0);
    assert_eq!(bottom_full_height(Some(340.0)), 163.0);
    assert_eq!(bottom_full_height(Some(345.0)), 165.0);
    assert_eq!(bottom_full_height(Some(346.0)), BOTTOM_FULL_HEIGHT);
    assert_eq!(bottom_full_height(Some(360.0)), BOTTOM_FULL_HEIGHT);
    assert_eq!(bottom_full_height(Some(680.0)), BOTTOM_FULL_HEIGHT);

    // Bottom edge auto-collapses strictly below 340 pt height.
    assert!(PerfLayout::BottomFull.is_forced_compact(1_000.0, 339.0));
    assert_eq!(
        PerfLayout::BottomFull.effective_for_viewport(1_000.0, 339.0),
        PerfLayout::BottomTape
    );
    assert!(PerfLayout::BottomTape.is_forced_compact(1_000.0, 320.0));
    assert!(!PerfLayout::BottomFull.is_forced_compact(1_000.0, 340.0));
    assert_eq!(
        PerfLayout::BottomFull.effective_for_viewport(1_000.0, 340.0),
        PerfLayout::BottomFull
    );
    assert!(!PerfLayout::BottomFull.is_forced_compact(1_000.0, 0.0));
    assert!(!PerfLayout::BottomFull.is_forced_compact(1_000.0, f32::NAN));

    // Right edge auto-collapses when right_full_width(avail_w) < 220 pt (avail_w < 508 pt).
    assert!(right_full_width(420.0) < RIGHT_AUTO_TAPE_WIDTH);
    assert!(PerfLayout::RightFull.is_forced_compact(420.0, 360.0));
    assert_eq!(
        PerfLayout::RightFull.effective_for_viewport(420.0, 360.0),
        PerfLayout::RightTape
    );
    assert!(PerfLayout::RightFull.is_forced_compact(507.0, 600.0));
    assert!(!PerfLayout::RightFull.is_forced_compact(508.0, 600.0));
    assert_eq!(
        PerfLayout::RightFull.effective_for_viewport(508.0, 600.0),
        PerfLayout::RightFull
    );
    assert!(!PerfLayout::RightFull.is_forced_compact(0.0, 600.0));
    assert!(!PerfLayout::RightFull.is_forced_compact(f32::NAN, 600.0));
}

#[test]
fn window_snapshot_returns_raw_stage_exclusive_ms_breaches_host_spans_and_launch_origin() {
    use crate::{HostSpanId, HostSpanTable};
    use rune::{FrameStage, StageBoundary};

    let stage_span = |obs: &PerfObserverHandle,
                      base: Instant,
                      start_us: u64,
                      end_us: u64,
                      st: FrameStage,
                      seq: u64| {
        obs.observe_stage_parts_for_test(
            base + Duration::from_micros(start_us),
            st,
            StageBoundary::Begin,
            Some(seq),
        );
        obs.observe_stage_parts_for_test(
            base + Duration::from_micros(end_us),
            st,
            StageBoundary::End,
            Some(seq),
        );
    };

    let origin = launch_origin();
    let table = HostSpanTable::new(&["host.sync"]).unwrap();
    let span_id = HostSpanId::new(0).unwrap();
    let mut feed = PerfProcessFeed::manual().with_origin(origin);
    let mut panel = PerfPanelState::new(MonitorConfig {
        work_budget: Duration::from_millis(5),
        minimum_samples: 2,
        ..Default::default()
    })
    .unwrap()
    .with_origin(origin)
    .with_host_span_table(table);

    assert_eq!(panel.launch_origin(), origin);
    assert_eq!(feed.origin(), origin);
    assert!(!panel.is_seeded());

    let _out = panel.show(&mut feed, origin, 0.0);
    let obs = panel.observer();
    let spans = panel.host_spans();

    // Frame 1 (calm, origin + 500 ms): Layout 1.5 ms + Paint 0.5 ms = 2.0 ms.
    let f1 = at_ms(origin, 500);
    stage_span(&obs, f1, 0, 1_500, FrameStage::Layout, 1);
    stage_span(&obs, f1, 1_500, 2_000, FrameStage::Paint, 1);
    obs.observe_encoded_parts_for_test(
        f1 + Duration::from_micros(2_000),
        1,
        FrameOutcome::Drawn,
        Some(1.4),
        Some(0.6),
        None,
        None,
    );

    // Frame 2 (breach, origin + 1_200 ms): Redraw wraps Runtime 1.0 ms (600 us host span) + Text 4.2 ms + Paint 1.8 ms.
    let f2 = at_ms(origin, 1_200);
    obs.observe_stage_parts_for_test(f2, FrameStage::Redraw, StageBoundary::Begin, Some(2));
    obs.observe_stage_parts_for_test(f2, FrameStage::Runtime, StageBoundary::Begin, Some(2));
    let tok = spans
        .enter_span_at(span_id, f2 + Duration::from_micros(100))
        .expect("gate enabled");
    spans.exit_span_at(tok, f2 + Duration::from_micros(700));
    obs.observe_stage_parts_for_test(
        f2 + Duration::from_micros(1_000),
        FrameStage::Runtime,
        StageBoundary::End,
        Some(2),
    );
    stage_span(&obs, f2, 1_000, 5_200, FrameStage::Text, 2);
    stage_span(&obs, f2, 5_200, 7_000, FrameStage::Paint, 2);
    obs.observe_stage_parts_for_test(
        f2 + Duration::from_micros(7_000),
        FrameStage::Redraw,
        StageBoundary::End,
        Some(2),
    );
    obs.observe_encoded_parts_for_test(
        f2 + Duration::from_micros(7_000),
        2,
        FrameOutcome::Drawn,
        Some(5.2),
        Some(1.8),
        None,
        None,
    );

    assert!(feed.push_sample(mem_sample(at_ms(origin, 1_500), 128, 64)));
    feed.record_rest_reclaim(at_ms(origin, 2_000), 128 * 1024 * 1024, 120 * 1024 * 1024);

    let now = at_ms(origin, 2_050);
    let _out = panel.poll_with_clock(&mut feed, now, 2.05, true);

    // Guard accessor exposes exact raw exclusive stage durations, largest_non_pacing_stage,
    // full recent_breaches with stages, launch-origin timestamps, and live host spans.
    {
        let guard = panel.window_snapshot(now).expect("live window snapshot");
        assert_eq!(guard.origin(), origin);
        assert_eq!(guard.config().minimum_samples, 2);
        let snap = guard.snapshot();
        let breaches: Vec<_> = snap.recent_breaches().collect();
        assert_eq!(breaches.len(), 1);
        let br = breaches[0];
        assert_eq!(br.seq, 2);
        assert!((guard.at_ms(br.at) - 1_207.0).abs() < 1e-3);
        let stages = br.stages.expect("breach retains raw StageTimes");
        assert_eq!(
            stages.get(FrameStage::Runtime),
            Duration::from_micros(1_000)
        );
        assert_eq!(stages.get(FrameStage::Text), Duration::from_micros(4_200));
        assert_eq!(stages.get(FrameStage::Paint), Duration::from_micros(1_800));
        assert_eq!(stages.largest_non_pacing_stage(), Some(FrameStage::Text));

        let host_rows = guard.recent_host_spans();
        assert_eq!(host_rows.len(), 1);
        assert_eq!(host_rows[0].name, "host.sync");
        assert_eq!(host_rows[0].duration_us, 600);
    }

    // Closure accessor returns matching origin and snapshot data.
    let via_closure = panel
        .with_window_snapshot(now, |snap, o| {
            assert_eq!(o, origin);
            snap.frames().count()
        })
        .unwrap();
    assert_eq!(via_closure, 2);

    // Live published PanelSnapshot omits redundant WindowMetrics::frames (passive charts read
    // LiveRing directly) while keeping worst/memory/rest timestamps aligned to launch origin.
    let pub_snap = panel.snapshot().unwrap();
    assert!(pub_snap.window.frames.is_empty());
    assert!((pub_snap.window.worst.unwrap().point.at_ms - 1_207.0).abs() < 1e-3);
    assert!((pub_snap.process.samples[0].at_ms - 1_500.0).abs() < 1e-3);
    assert!((pub_snap.process.last_rest_reclaim_at_ms.unwrap() - 2_000.0).abs() < 1e-3);

    // Freezing populates full WindowMetrics::frames immediately (BEFORE polling) so charts never
    // flash empty on the Live -> Frozen transition.
    panel.control(Control::Freeze, now, &feed);
    let frozen_immediate = panel.snapshot().unwrap();
    assert_eq!(frozen_immediate.window.capture, Capture::Frozen);
    assert_eq!(frozen_immediate.window.frames.len(), 2);
    assert_eq!(frozen_immediate.window.frame_count(), 2);
    assert!((frozen_immediate.window.frames[0].at_ms - 502.0).abs() < 1e-3);
    assert!((frozen_immediate.window.frames[1].at_ms - 1_207.0).abs() < 1e-3);
    let _out = panel.poll_with_clock(&mut feed, now, 2.05, true);
    assert_eq!(panel.snapshot().unwrap().window.frames.len(), 2);

    // Seeded mode returns None / empty for live monitor accessors.
    panel.install_seeded(std::rc::Rc::new(PanelSnapshot::default()));
    assert!(panel.is_seeded());
    assert!(panel.window_snapshot(now).is_none());
    assert!(panel.with_window_snapshot(now, |_, _| ()).is_none());
    assert!(panel.last_host_attribution().is_none());
    assert!(panel.recent_host_spans().is_empty());
}

#[test]
fn live_chart_pace_throttles_165hz_bumps_to_30hz_and_flushes_immediately() {
    let base = launch_origin();
    let mut feed = PerfProcessFeed::manual().with_origin(base);
    let mut panel = PerfPanelState::default()
        .with_origin(base)
        .with_layout(PerfLayout::BottomFull);
    let _out = panel.show(&mut feed, base, 0.0);
    let obs = panel.observer();
    let gen_cell = obs.drawn_gen();
    let start_gen = gen_cell.get();

    let push = |ms: u64, seq: u64, upd: f64, enc: f64| {
        obs.observe_encoded_parts_for_test(
            at_ms(base, ms),
            seq,
            FrameOutcome::Drawn,
            Some(upd),
            Some(enc),
            None,
            None,
        );
    };
    // 18 calm frames at 4 ms intervals (~250 Hz over 68 ms): paced at 33 ms (~30 Hz: bumps at
    // t=0 ms and t=36 ms -> 2 total, leaving t=40..68 ms buffered in Pending).
    for i in 0..18u64 {
        push(i * 4, i + 1, 2.0, 0.5);
    }
    assert_eq!(panel.live_ring_bars().len(), 18);
    assert_eq!(gen_cell.get() - start_gen, 2, "calm 250 Hz burst must coalesce to 33 ms pacing");

    // Ceiling step-up bumps drawn_gen immediately even inside the 33 ms pacing window.
    let before_spike = gen_cell.get();
    push(66, 19, 24.0, 2.0);
    assert!(panel.ceil_ms() > 8.0);
    assert_eq!(gen_cell.get(), before_spike + 1, "ceiling step-up must bypass pacing");

    // Ordinary budget breach below the already-raised ceiling still bypasses the 33 ms window.
    let ceil_after_spike = panel.ceil_ms();
    push(67, 20, 18.0, 1.0);
    assert_eq!(panel.ceil_ms(), ceil_after_spike);
    assert_eq!(gen_cell.get(), before_spike + 2, "budget breach must bypass 33 ms pacing");

    // Trailing calm frame inside the 33 ms window buffers in Pending, then flushes on Publish.
    push(68, 21, 2.0, 0.5);
    assert_eq!(gen_cell.get(), before_spike + 2);
    let pub_out = panel.poll_with_clock(&mut feed, at_ms(base, 400), 0.4, true);
    assert!(pub_out.changed);
    assert_eq!(gen_cell.get(), before_spike + 3, "publish must flush buffered trailing bars");

    // Control::Clear resets pacing and bumps drawn_gen immediately.
    panel.control(Control::Clear, at_ms(base, 410), &feed);
    assert_eq!(gen_cell.get(), before_spike + 4);
    panel.close();
}

#[test]
fn waterfall_classifies_input_and_motion_stages_under_host() {
    assert_eq!(
        super::waterfall::stage_name_to_waterfall_idx(Some("input")),
        Some(0)
    );
    assert_eq!(
        super::waterfall::stage_name_to_waterfall_idx(Some("motion")),
        Some(0)
    );
    assert_eq!(
        super::waterfall::stage_name_to_waterfall_idx(Some("a11y")),
        Some(0)
    );
    assert_eq!(super::format::stage_pretty_label(rune::FrameStage::A11y), "A11y");
}

#[test]
fn waterfall_and_pretty_labels_cover_all_known_stages() {
    use crate::StageGroup as G;
    use rune::FrameStage as S;
    assert_eq!(super::waterfall::stage_name_to_waterfall_idx(Some("poll")), Some(0));
    assert_eq!(super::waterfall::stage_name_to_waterfall_idx(Some("occlude")), Some(4));
    assert_eq!(super::waterfall::stage_name_to_waterfall_idx(Some("layers")), Some(4));
    assert_eq!(super::waterfall::stage_name_to_waterfall_idx(Some("damage")), Some(5));
    assert_eq!(super::format::stage_pretty_label(S::Poll), "Poll");
    assert_eq!(super::format::stage_pretty_label(S::Damage), "Damage");
    assert_eq!(super::format::stage_pretty_label(S::Occlude), "Occlude");
    assert_eq!(super::format::stage_pretty_label(S::Layers), "Layers");
    for stage in crate::stages::ALL_STAGES {
        let want = match crate::default_stage_group(stage) {
            G::Host => Some(0), G::View => Some(1), G::Layout => Some(2),
            G::Text => Some(3), G::Paint => Some(4), G::EncodeSubmit => Some(5),
            G::Pacing | G::Other => None,
        };
        let name = crate::stages::stage_name(stage);
        assert_eq!(super::waterfall::stage_name_to_waterfall_idx(Some(name)), want, "{name}");
        assert_ne!(super::format::stage_pretty_label(stage), "Other", "{name}");
    }
}
