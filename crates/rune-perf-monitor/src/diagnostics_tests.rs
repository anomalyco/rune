//! Unit tests for W26 diagnostic schema additions (`rune.perf.v1`) and the 7 `rune-perf-monitor`
//! correctness/performance bug fixes.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use rune::time::Instant;
use rune::{
    CompletedGpuTime, FrameCacheCounts, FrameFastPaths, FrameGate, FrameGpuStats,
    FrameObservation, FrameOutcome, FrameStage, StageBoundary,
};
use rune_present::timing::encoded::FrameReports;
use rune_present::timing::stage::{
    HostObservability, ObservationRegistration, StageGuard, WindowObservability,
};

use crate::export_tests::{Json, JsonParser};
use crate::{
    ChromeTraceRecorder, CompletedPresentTime, DamageFastPathSnapshot, ExportFrame,
    ExportMeta, FrameExecPath, FramePacingCode, HostSpanId, HostSpanTable, MonitorConfig,
    PacingFastPathSnapshot, PaintKeepFastPathSnapshot, PaintKeepMissReason, PoseDirtySubreason,
    PoseFastPathSnapshot, PoseNoArmedReason, PoseRejectReason, PoseTelemetry, RemountBlockerCounts,
    RemountFastPathSnapshot, WindowMonitor,
};

fn t(base: Instant, us: u64) -> Instant {
    base + Duration::from_micros(us)
}

#[test]
fn bug1_interval_track_preserves_damage_across_transient_none_frames() {
    let base = rune::time::now();
    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    mon.set_visible(true);
    mon.set_export_recording(true);

    let rem = RemountFastPathSnapshot::new(11, 5, RemountBlockerCounts::default());
    let mut dmg = DamageFastPathSnapshot::new().with_producer(22);
    dmg.record_frame(100, Some("first"));

    // Frame 1 seeds the damage baseline.
    let fp1 = FrameFastPaths::new(1, 1, rem, None).with_damage(Some(dmg));
    mon.observe(FrameObservation::FastPaths(&fp1));
    mon.observe_encoded_parts(
        t(base, 1_000),
        1,
        rune::FrameOutcome::Drawn,
        Some(1.0),
        Some(0.5),
        None,
        None,
    );

    // Frame 2 is a transient Win32 drag-resize frame where damage == None.
    let fp2 = FrameFastPaths::new(1, 2, rem, None).with_damage(None);
    mon.observe(FrameObservation::FastPaths(&fp2));
    mon.observe_encoded_parts(
        t(base, 2_000),
        2,
        rune::FrameOutcome::Drawn,
        Some(1.0),
        Some(0.5),
        None,
        None,
    );

    // Baseline must remain intact with zero interval resets!
    let mid = mon
        .snapshot(t(base, 2_000))
        .fast_paths()
        .expect("fast paths active")
        .damage
        .expect("damage baseline preserved across transient None");
    assert_eq!(mid.interval_resets, 0);
    assert_eq!(mid.observed_samples, 1);

    // Frame 3 resumes damage telemetry seamlessly without resetting baseline.
    dmg.record_frame(20, None);
    dmg.record_frame(100, Some("most of it changed"));
    let fp3 = FrameFastPaths::new(1, 3, rem, None).with_damage(Some(dmg));
    mon.observe(FrameObservation::FastPaths(&fp3));
    mon.observe_encoded_parts(
        t(base, 3_000),
        3,
        rune::FrameOutcome::Drawn,
        Some(1.0),
        Some(0.5),
        None,
        None,
    );

    let after = mon
        .snapshot(t(base, 3_000))
        .fast_paths()
        .expect("fast paths")
        .damage
        .expect("damage interval continued");
    assert_eq!(after.interval_resets, 0);
    assert_eq!(after.observed_samples, 2);
    assert_eq!(after.partial_frames, 1);
    assert_eq!(after.whole_frames, 1);

    // Explicit gate-epoch restart with damage == None DOES reset and clear damage.
    let fp4 = FrameFastPaths::new(2, 4, rem, None).with_damage(None);
    mon.observe(FrameObservation::FastPaths(&fp4));
    let restarted = mon
        .snapshot(t(base, 4_000))
        .fast_paths()
        .expect("restarted");
    assert_eq!(restarted.damage, None);
}

#[test]
fn bug5_post_frame_a11y_none_seq_does_not_mutate_stale_drawn_frame_after_unchanged() {
    let base = rune::time::now();
    let mut mon = WindowMonitor::new(MonitorConfig {
        work_budget: Duration::from_millis(5),
        export_capacity: 16,
        ..Default::default()
    })
    .unwrap();
    mon.set_visible(true);
    mon.set_export_recording(true);

    // Frame 1: Drawn with 1.5 ms work.
    mon.observe_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(1));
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

    // Frame 2: Unchanged quiet attempt (omitted from export ring).
    mon.observe_stage_parts(t(base, 10_000), FrameStage::Redraw, StageBoundary::Begin, Some(2));
    mon.observe_stage_parts(t(base, 10_050), FrameStage::Redraw, StageBoundary::End, Some(2));
    mon.observe_encoded_parts(
        t(base, 10_060),
        2,
        FrameOutcome::Unchanged,
        None,
        None,
        None,
        None,
    );

    // Post-frame A11y with seq = None after Unchanged MUST NOT mutate stale Drawn frame 1!
    mon.observe_stage_parts(t(base, 10_100), FrameStage::A11y, StageBoundary::Begin, None);
    mon.observe_stage_parts(t(base, 30_100), FrameStage::A11y, StageBoundary::End, None);

    let latest = mon.latest_frame().expect("frame 1 retained");
    assert_eq!(latest.seq, 1);
    assert_eq!(latest.work, Some(Duration::from_micros(1_500)));
    assert_eq!(
        latest.stages.expect("frame 1 stages").get(FrameStage::A11y),
        Duration::ZERO
    );
    assert_eq!(mon.snapshot(t(base, 31_000)).latency().breaches(), 0);
    let exp = mon.capture_export_at(t(base, 31_000), ExportMeta::default(), None, "off");
    assert_eq!(exp.frames.len(), 1);
    assert_eq!(exp.frames[0].work_us(), Some(1_500));
    assert_eq!(
        exp.frames[0].stage_us(crate::stages::stage_index(FrameStage::A11y).unwrap()),
        0
    );
}

#[test]
fn bug6_post_encoded_and_post_redraw_a11y_host_spans_are_accepted_instead_of_dropped() {
    let base = rune::time::now();
    let table = HostSpanTable::new(&["view_build", "a11y_diff"]).unwrap();
    let mut mon = WindowMonitor::new(MonitorConfig {
        work_budget: Duration::from_millis(5),
        export_capacity: 16,
        ..Default::default()
    })
    .unwrap()
    .with_host_span_table(table);
    mon.set_visible(true);
    mon.set_export_recording(true);
    let spans = mon.host_spans();
    let view_span = HostSpanId::new(0).unwrap();
    let a11y_span = HostSpanId::new(1).unwrap();

    // Real desktop host sequence: Redraw::End -> Encoded (transitions scratch to Idle) ->
    // Host::a11y_turn emits FrameStage::A11y Begin/End with a11y_diff host span!
    mon.observe_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(1));
    mon.observe_stage_parts(t(base, 100), FrameStage::Runtime, StageBoundary::Begin, Some(1));
    spans.record_host_span_at(view_span, t(base, 150), t(base, 450), || {});
    mon.observe_stage_parts(t(base, 500), FrameStage::Runtime, StageBoundary::End, Some(1));
    mon.observe_stage_parts(t(base, 600), FrameStage::Redraw, StageBoundary::End, Some(1));
    mon.observe_encoded_parts(
        t(base, 650),
        1,
        FrameOutcome::Drawn,
        Some(5.0),
        Some(1.0),
        None,
        None,
    );

    // Post-encoded A11y runs while HostSpanScratch is Idle and backfills onto Drawn seq 1.
    mon.observe_stage_parts(t(base, 700), FrameStage::A11y, StageBoundary::Begin, Some(1));
    spans.record_host_span_at(a11y_span, t(base, 720), t(base, 1_120), || {});
    mon.observe_stage_parts(t(base, 1_200), FrameStage::A11y, StageBoundary::End, Some(1));

    let attr = mon.last_drawn_host_attribution().expect("attribution");
    let crate::HostAttribution::Available(sum) = attr else {
        panic!("expected Available host attribution, got {attr:?}");
    };
    let a11y_idx = crate::stages::stage_index(FrameStage::A11y).unwrap() as u8;
    let a11y_entry = sum
        .entries()
        .iter()
        .find(|e| e.stage_idx == a11y_idx && e.span_id == 1)
        .expect("post-encoded a11y/a11y_diff host span must be backfilled");
    assert_eq!(a11y_entry.us, 400);
    assert_eq!(sum.stage_attributed_us[usize::from(a11y_idx)], 400);
    assert!(
        mon.host_spans_for_seq(1)
            .expect("frame_host_spans updated")
            .entries()
            .iter()
            .any(|e| e.stage_idx == a11y_idx && e.span_id == 1 && e.us == 400)
    );

    let raw = mon
        .capture_export_at(t(base, 1_300), ExportMeta::default(), None, "off")
        .to_json_string();
    let parsed = JsonParser::parse(&raw).expect("valid JSON");
    assert!(
        parsed
            .get("summary")
            .get("topHostSpans")
            .as_arr()
            .iter()
            .any(|s| s.get("stage").as_str() == "a11y" && s.get("span").as_str() == "a11y_diff"),
        "post-encoded a11y/a11y_diff span must appear in summary.topHostSpans"
    );
    assert_eq!(
        parsed.get("spikes").as_arr()[0]
            .get("hostSpansMs")
            .get("a11y/a11y_diff")
            .as_f64(),
        0.4
    );

    // Subsequent Unchanged attempt followed by off-frame A11y(seq = None) MUST NOT mutate seq 1!
    mon.observe_encoded_parts(
        t(base, 2_000),
        2,
        FrameOutcome::Unchanged,
        None,
        None,
        None,
        None,
    );
    mon.observe_stage_parts(t(base, 2_100), FrameStage::A11y, StageBoundary::Begin, None);
    spans.record_host_span_at(a11y_span, t(base, 2_120), t(base, 2_920), || {});
    mon.observe_stage_parts(t(base, 3_000), FrameStage::A11y, StageBoundary::End, None);
    let seq1_after = mon.host_spans_for_seq(1).expect("seq 1 preserved");
    let after_entry = seq1_after
        .entries()
        .iter()
        .find(|e| e.stage_idx == a11y_idx && e.span_id == 1)
        .expect("seq 1 a11y span unchanged");
    assert_eq!(after_entry.us, 400);
}

#[test]
fn richer_held_peak_survives_spike_dedup_after_ring_eviction_and_dormant_gate_skips_persist() {
    let base = rune::time::now();
    // 1. Dormant ring preserves early GateSkip counts before first frame and across materialization.
    let mut dormant_mon = WindowMonitor::new(MonitorConfig {
        work_budget: Duration::from_millis(5),
        export_capacity: 4,
        ..Default::default()
    })
    .unwrap();
    dormant_mon.set_export_recording(true);
    dormant_mon.set_trace_recording(true);
    assert!(!dormant_mon.is_export_ring_allocated());
    dormant_mon.observe(FrameObservation::GateSkip(FramePacingCode::SkipStale));
    dormant_mon.observe(FrameObservation::GateSkip(FramePacingCode::SkipDrain));
    assert!(!dormant_mon.is_export_ring_allocated());

    let dormant_json = JsonParser::parse(
        &dormant_mon
            .capture_export_at(t(base, 500), ExportMeta::default(), None, "off")
            .to_json_string(),
    )
    .expect("valid JSON");
    let gs = dormant_json.get("summary").get("ring").get("gateSkips");
    assert_eq!(gs.get("total").as_f64(), 2.0);
    assert_eq!(gs.get("stale").as_f64(), 1.0);
    assert_eq!(gs.get("drain").as_f64(), 1.0);

    // Materialize ring via a real FrameReports breach frame with rich GPU + exec_path metadata and
    // NO host span table (`host_valid() == false`).
    let mon = Rc::new(RefCell::new(dormant_mon));
    let gate: FrameGate = mon.borrow().gate();
    let sink = mon.clone();
    let obs = HostObservability::new(
        WindowObservability {
            on_frame_observation: Some(ObservationRegistration {
                gate,
                hook: Box::new(move |ev| sink.borrow_mut().observe(ev)),
            }),
            ..Default::default()
        },
        Some("main"),
    );
    let mut reports = FrameReports::with_observability(
        None,
        obs.wants_stages(),
        obs.observation_slot(),
        Some("main"),
    );
    mon.borrow_mut().set_visible(true);

    {
        let mut scope = obs.enter_frame(&mut reports);
        let saved = scope.saved_attempt();
        scope.end();
        reports.set_gpu_stats(FrameGpuStats::new(
            Some(1_100),
            55,
            3,
            100,
            Some("surface forces whole"),
        ));
        reports.set_exec_path(FrameExecPath::Commit);
        reports.set_pacing_code(FramePacingCode::Tick);
        reports.drawn_with_present(
            Some(t(base, 10_000)),
            Some(t(base, 10_200)),
            None,
            t(base, 1_000),
            7.0,
            false,
        );
        reports.end_attempt(saved);
    }

    // Push 6 calm frames to evict seq 0 from the 4-slot export ring while seq 0 stays in BOTH
    // `recent_breaches` and `held_peak`.
    for i in 1..=6u64 {
        mon.borrow_mut().observe_encoded_parts(
            t(base, 20_000 + i * 1_000),
            i,
            FrameOutcome::Drawn,
            Some(1.0),
            Some(0.5),
            None,
            None,
        );
    }

    let parsed = JsonParser::parse(
        &mon.borrow()
            .capture_export_at(t(base, 30_000), ExportMeta::default(), None, "off")
            .to_json_string(),
    )
    .expect("valid JSON");
    // Dormant GateSkip counts survived materialization into the active ring.
    assert_eq!(
        parsed
            .get("summary")
            .get("ring")
            .get("gateSkips")
            .get("total")
            .as_f64(),
        2.0
    );
    // Richer held_peak metadata must survive deduplication against recent_breaches fallback.
    let spike = parsed
        .get("spikes")
        .as_arr()
        .iter()
        .find(|s| s.get("seq").as_f64() == 0.0)
        .expect("evicted held peak seq 0 in spikes");
    assert_eq!(spike.get("drawCalls").as_f64(), 55.0);
    assert_eq!(spike.get("wholeWhy").as_str(), "surface forces whole");
    assert_eq!(spike.get("path").as_str(), "commit");
    assert_eq!(spike.get("pacing").as_str(), "tick");
    assert_eq!(spike.get("presentWaitMs").as_f64(), 0.2);

    // 2. Armed trigger freeze re-syncs cached gauge bytes after allocating frozen gauges snapshot.
    let mut armed = WindowMonitor::new(MonitorConfig {
        work_budget: Duration::from_millis(5),
        export_capacity: 8,
        ..Default::default()
    })
    .unwrap();
    armed.set_visible(true);
    armed.control(crate::Control::Arm, t(base, 0));
    armed.observe_encoded_parts(
        t(base, 1_000),
        1,
        FrameOutcome::Drawn,
        Some(7.0),
        Some(1.0),
        None,
        None,
    );
    assert_eq!(armed.snapshot(t(base, 1_000)).capture(), crate::Capture::Frozen);
    if procwatch::gauges_enabled() {
        assert_eq!(armed.cached_gauge_bytes(), armed.retained_bytes());
    }
}

#[test]
fn bug3_and_bug4_trace_ring_clamp_and_async_gpu_time_metadata() {
    crate::chrome_trace::verify_reserve_clamp_preserves_order();

    let base = rune::time::now();
    let mut rec = ChromeTraceRecorder::new(64);
    rec.set_recording(true);
    rec.record_encoded_parts(
        t(base, 2_000_000),
        7,
        FrameOutcome::Drawn,
        None,
        Some(1.0),
        Some(0.5),
        Some(120.0),
        None,
        None,
        Some(FrameGpuStats::new(None, 48, 3, 22, Some("layer"))),
    );
    rec.observe(FrameObservation::GpuTime(CompletedGpuTime {
        seq: 7,
        gpu_us: 1_320,
    }));

    let parsed = JsonParser::parse(&rec.snapshot().to_json_string()).expect("valid JSON");
    let gpu_ev = parsed
        .get("traceEvents")
        .as_arr()
        .iter()
        .find(|e| e.get("name").as_str() == "gpu_frame")
        .expect("gpu_frame span");
    let args = gpu_ev.get("args");
    assert_eq!(args.get("seq").as_f64(), 7.0);
    assert_eq!(args.get("gpu_us").as_f64(), 1_320.0);
    assert_eq!(args.get("draw_calls").as_f64(), 48.0);
    assert_eq!(args.get("render_passes").as_f64(), 3.0);
    assert_eq!(args.get("damage_pct").as_f64(), 22.0);
}

#[test]
fn export_frame_size_new_cols_dictionaries_presented_backfill_and_fast_paths_json() {
    assert_eq!(std::mem::size_of::<ExportFrame>(), 184);

    let mon = Rc::new(RefCell::new(
        WindowMonitor::new(MonitorConfig {
            work_budget: Duration::from_millis(5),
            export_capacity: 32,
            ..Default::default()
        })
        .unwrap(),
    ));
    let gate: FrameGate = mon.borrow().gate();
    let sink = mon.clone();
    let obs = HostObservability::new(
        WindowObservability {
            on_frame_observation: Some(ObservationRegistration {
                gate,
                hook: Box::new(move |ev| sink.borrow_mut().observe(ev)),
            }),
            ..Default::default()
        },
        Some("main"),
    );
    let mut reports = FrameReports::with_observability(
        None,
        obs.wants_stages(),
        obs.observation_slot(),
        Some("main"),
    );
    mon.borrow_mut().set_visible(true);
    mon.borrow_mut().set_export_recording(true);

    let base = rune::time::now();
    let rem = RemountFastPathSnapshot::new(1, 10, RemountBlockerCounts::default());

    let mut pk = PaintKeepFastPathSnapshot::new().with_producer(1);
    pk.frames_built = 10;
    pk.hits = 100;
    pk.unshifted_hits = 80;
    pk.shifted_hits = 20;

    let mut pose_tel = PoseTelemetry::default();
    pose_tel.wheel_frames_total = 5;
    pose_tel.pose_only_frames = 3;
    pose_tel.arms_committed = 1;

    let mut pacing = PacingFastPathSnapshot::new().with_producer(1);
    pacing.hw_period_us = 8_333;
    pacing.effective_period_us = 8_333;
    pacing.admitted_tick = 10;
    pacing.drain_floor_us = 16_666;
    pacing.drain_plateau_us = 16_666;
    pacing.drain_last_pre_skip_lag_us = 25_000;
    pacing.drain_last_post_skip_lag_us = 16_666;
    pacing.drain_probes_improved = 1;
    pacing.drain_probes_unchanged = 2;
    pacing.drain_probes_inconclusive = 1;
    pacing.drain_floor_latches = 1;

    // Frame 0: seeds fast-path baselines and carries new stages + exec_path + pacing_code + whole_why.
    {
        let mut scope = obs.enter_frame(&mut reports);
        let saved = scope.saved_attempt();
        {
            let _poll = StageGuard::enter(FrameStage::Poll);
            let _layers = StageGuard::enter(FrameStage::Layers);
            let _occlude = StageGuard::enter(FrameStage::Occlude);
            let _damage = StageGuard::enter(FrameStage::Damage);
        }
        scope.end();
        let fp0 = FrameFastPaths::new(1, 0, rem, None)
            .with_paint_keep(Some(pk))
            .with_pose(Some(PoseFastPathSnapshot::new(1, pose_tel)))
            .with_pacing(Some(pacing));
        reports.deliver_fast_paths(&fp0);
        reports.set_cache_counts(FrameCacheCounts::new(20, 5, 40, 10));
        reports.set_gpu_stats(FrameGpuStats::new(
            Some(900),
            64,
            3,
            100,
            Some("most of it changed"),
        ));
        reports.set_exec_path(FrameExecPath::DoubleBuildShape);
        reports.set_pacing_code(FramePacingCode::Tick);
        reports.set_paint_passes(2);
        let seq0 = reports.drawn_with_present(
            Some(t(base, 8_000)),
            Some(t(base, 8_250)),
            Some(t(base, 16_667)),
            base,
            6.0,
            false,
        );
        assert_eq!(seq0, Some(0));
        reports.end_attempt(saved);
    }

    // Deliver GateSkip and async PresentedTime backfill for seq 0.
    reports.deliver_gate_skip(FramePacingCode::SkipStale);
    reports.deliver_gate_skip(FramePacingCode::SkipSubmitGap);
    reports.deliver_presented_time(CompletedPresentTime {
        seq: 0,
        present_dt_us: Some(16_670),
        target_lag_us: Some(-180),
    });

    // Advance fast-path deltas on Frame 1.
    pk.frames_built += 4;
    pk.double_build_frames += 1;
    pk.hits += 30;
    pk.unshifted_hits += 25;
    pk.shifted_hits += 5;
    pk.record_miss(PaintKeepMissReason::ClipChanged);
    pk.record_miss(PaintKeepMissReason::ClipChanged);

    pose_tel.wheel_frames_total += 4;
    pose_tel.pose_only_frames += 3;
    pose_tel.pose_only_16b_writes += 3;
    pose_tel.pose_only_bytes_written += 48;
    pose_tel.record_rejected(PoseRejectReason::NoArmedLayer);
    pose_tel.record_no_armed_subreason(PoseNoArmedReason::NotCaptured);
    pose_tel.record_dirty_subreason(PoseDirtySubreason::AnimationActive);
    pose_tel.record_blocking_anim_sources(0x0005);
    pose_tel.record_arm_committed();
    pose_tel.record_zero_yield_suppression();

    pacing.hw_period_us = 8_333;
    pacing.effective_period_us = 16_667;
    pacing.admitted_tick += 3;
    pacing.admitted_urgent += 1;
    pacing.quiet_unclaimed += 2;
    pacing.display_link_skips_stale += 1;
    pacing.acquire_misses_slot_busy += 1;
    pacing.scanout_on_time += 3;
    pacing.scanout_late += 1;
    pacing.timer_oversleeps_minor += 1;
    pacing.transactional_presents += 1;
    pacing.drain_floor_us = 8_333;
    pacing.drain_plateau_us = 16_666;
    pacing.drain_last_pre_skip_lag_us = 33_333;
    pacing.drain_last_post_skip_lag_us = 16_666;
    pacing.drain_probes_improved += 2;
    pacing.drain_probes_unchanged += 1;
    pacing.drain_probes_inconclusive += 1;
    pacing.drain_floor_latches += 1;

    {
        let mut scope = obs.enter_frame(&mut reports);
        let saved = scope.saved_attempt();
        scope.end();
        let fp1 = FrameFastPaths::new(1, 1, rem, None)
            .with_paint_keep(Some(pk))
            .with_pose(Some(PoseFastPathSnapshot::new(1, pose_tel)))
            .with_pacing(Some(pacing));
        reports.deliver_fast_paths(&fp1);
        reports.set_exec_path(FrameExecPath::PoseOnly);
        reports.set_pacing_code(FramePacingCode::UrgentNow);
        let seq1 = reports.drawn_with_present(
            Some(t(base, 24_000)),
            Some(t(base, 24_100)),
            None,
            t(base, 23_000),
            0.6,
            true,
        );
        assert_eq!(seq1, Some(1));
        reports.end_attempt(saved);
    }

    // Quiet unchanged and skipped attempts omitted from ring update omittedUnchanged/omittedSkipped.
    mon.borrow_mut().observe_encoded_parts(
        t(base, 30_000),
        2,
        FrameOutcome::Unchanged,
        None,
        None,
        None,
        None,
    );
    mon.borrow_mut().observe_encoded_parts(
        t(base, 31_000),
        3,
        FrameOutcome::Skipped,
        None,
        None,
        None,
        None,
    );

    let meta = ExportMeta::default()
        .with_app_commit(Some("abc1234"))
        .with_rune_commit(Some("def5678"))
        .with_window_focused(Some(true))
        .with_display_max_hz(Some(120.0))
        .with_pacing_mode(Some("display_link"))
        .with_pacing_cap(Some(120));

    let raw = mon
        .borrow()
        .capture_export_at(t(base, 32_000), meta, None, "off")
        .to_json_string();
    let parsed = JsonParser::parse(&raw).expect("valid RFC 8259 JSON");

    // 1. Optional ExportMeta fields.
    let m = parsed.get("meta");
    assert_eq!(m.get("appCommit").as_str(), "abc1234");
    assert_eq!(m.get("runeCommit").as_str(), "def5678");
    assert!(m.get("windowFocused").as_bool());
    assert_eq!(m.get("displayMaxHz").as_f64(), 120.0);
    assert_eq!(m.get("pacingMode").as_str(), "display_link");
    assert_eq!(m.get("pacingCap").as_f64(), 120.0);

    // 2. Dictionaries include execPaths, wholeReasons, pacingCodes, and 25 stages.
    let dicts = parsed.get("dictionaries");
    assert_eq!(dicts.get("stages").as_arr().len(), 25);
    assert_eq!(dicts.get("execPaths").as_arr().len(), FrameExecPath::COUNT);
    assert_eq!(dicts.get("pacingCodes").as_arr().len(), FramePacingCode::COUNT);
    assert_eq!(
        dicts.get("wholeReasons").as_arr()[0].as_str(),
        "most of it changed"
    );

    // 3. Horizon metadata under summary.caches & summary.ring.
    let summary = parsed.get("summary");
    assert_eq!(
        summary.get("caches").get("windowSamples").as_f64(),
        2.0
    );
    let ring = summary.get("ring");
    assert_eq!(ring.get("omittedUnchanged").as_f64(), 1.0);
    assert_eq!(ring.get("omittedSkipped").as_f64(), 1.0);
    assert_eq!(ring.get("gateSkips").get("total").as_f64(), 2.0);
    assert_eq!(ring.get("gateSkips").get("stale").as_f64(), 1.0);
    assert_eq!(ring.get("gateSkips").get("submitGap").as_f64(), 1.0);
    assert!(!ring.get("gateSkips").as_obj().contains_key("drain"));
    assert_eq!(
        ring.get("caches").get("memo").get("hits").as_f64(),
        20.0
    );
    assert_eq!(
        ring.get("caches").get("paint").get("hits").as_f64(),
        40.0
    );

    // 4. Tail columns on frames.cols + rows + spikes human fields.
    let cols: Vec<&str> = parsed
        .get("frames")
        .get("cols")
        .as_arr()
        .iter()
        .map(Json::as_str)
        .collect();
    assert_eq!(cols.len(), 28);
    assert_eq!(
        &cols[20..],
        &[
            "path",
            "wholeWhy",
            "paintPasses",
            "pacing",
            "presentWaitUs",
            "presentDtUs",
            "targetLagUs",
            "netAllocB"
        ]
    );
    let row0 = parsed.get("frames").get("rows").as_arr()[0].as_arr();
    assert_eq!(
        row0[20].as_f64(),
        f64::from(FrameExecPath::DoubleBuildShape.as_u8())
    );
    assert_eq!(row0[21].as_f64(), 0.0); // wholeReasons[0] == "most of it changed"
    assert_eq!(row0[22].as_f64(), 2.0); // paintPasses
    assert_eq!(row0[23].as_f64(), f64::from(FramePacingCode::Tick.as_u8()));
    assert_eq!(row0[24].as_f64(), 250.0); // presentWaitUs
    assert_eq!(row0[25].as_f64(), 16_670.0); // presentDtUs
    assert_eq!(row0[26].as_f64(), -180.0); // targetLagUs

    let spike0 = &parsed.get("spikes").as_arr()[0];
    assert_eq!(spike0.get("path").as_str(), "double_build_shape");
    assert_eq!(spike0.get("wholeWhy").as_str(), "most of it changed");
    assert_eq!(spike0.get("paintPasses").as_f64(), 2.0);
    assert_eq!(spike0.get("pacing").as_str(), "tick");
    assert_eq!(spike0.get("presentWaitMs").as_f64(), 0.25);
    assert_eq!(spike0.get("presentDtMs").as_f64(), 16.67);
    assert_eq!(spike0.get("targetLagMs").as_f64(), -0.18);

    // 5. fastPaths.{paintKeep, poseScroll, pacing} omit zero sub-reason keys!
    let fp = parsed.get("fastPaths");
    let pk_j = fp.get("paintKeep");
    assert_eq!(pk_j.get("framesBuilt").as_f64(), 4.0);
    assert_eq!(pk_j.get("doubleBuildFrames").as_f64(), 1.0);
    assert_eq!(pk_j.get("hits").as_f64(), 30.0);
    assert_eq!(pk_j.get("misses").as_f64(), 2.0);
    assert_eq!(pk_j.get("missReasons").as_obj().len(), 1);
    assert_eq!(pk_j.get("missReasons").get("clip_changed").as_f64(), 2.0);

    let ps_j = fp.get("poseScroll");
    assert_eq!(ps_j.get("poseOnlyFrames").as_f64(), 3.0);
    assert_eq!(ps_j.get("armsCommitted").as_f64(), 1.0);
    assert_eq!(ps_j.get("zeroYieldSuppressions").as_f64(), 1.0);
    assert_eq!(ps_j.get("blockingAnimSourcesMask").as_f64(), 5.0);
    assert_eq!(ps_j.get("rejections").as_obj().len(), 1);
    assert_eq!(ps_j.get("rejections").get("no_armed_layer").as_f64(), 1.0);
    assert_eq!(ps_j.get("noArmedSubreasons").as_obj().len(), 1);
    assert_eq!(
        ps_j.get("noArmedSubreasons").get("not_captured").as_f64(),
        1.0
    );
    assert_eq!(ps_j.get("dirtySubreasons").as_obj().len(), 1);
    assert_eq!(
        ps_j.get("dirtySubreasons").get("animation_active").as_f64(),
        1.0
    );

    let pc_j = fp.get("pacing");
    assert_eq!(pc_j.get("hwPeriodUs").as_f64(), 8_333.0);
    assert_eq!(pc_j.get("effectivePeriodUs").as_f64(), 16_667.0);
    assert_eq!(pc_j.get("admitted").get("tick").as_f64(), 3.0);
    assert_eq!(pc_j.get("admitted").get("urgent").as_f64(), 1.0);
    assert_eq!(pc_j.get("displayLinkSkips").as_obj().len(), 1);
    assert_eq!(pc_j.get("displayLinkSkips").get("stale").as_f64(), 1.0);
    assert_eq!(pc_j.get("acquireMisses").as_obj().len(), 1);
    assert_eq!(pc_j.get("acquireMisses").get("slotBusy").as_f64(), 1.0);
    assert_eq!(pc_j.get("scanout").get("onTime").as_f64(), 3.0);
    assert_eq!(pc_j.get("scanout").get("late").as_f64(), 1.0);
    assert_eq!(pc_j.get("timerOversleeps").get("minor").as_f64(), 1.0);
    assert_eq!(pc_j.get("transactionalPresents").as_f64(), 1.0);
    let dr_j = pc_j.get("drain");
    assert_eq!(dr_j.get("floorUs").as_f64(), 8_333.0);
    assert_eq!(dr_j.get("plateauUs").as_f64(), 16_666.0);
    assert_eq!(dr_j.get("lastPreSkipLagUs").as_f64(), 33_333.0);
    assert_eq!(dr_j.get("lastPostSkipLagUs").as_f64(), 16_666.0);
    assert_eq!(dr_j.get("probesImproved").as_f64(), 2.0);
    assert_eq!(dr_j.get("probesUnchanged").as_f64(), 1.0);
    assert_eq!(dr_j.get("probesInconclusive").as_f64(), 1.0);
    assert_eq!(dr_j.get("floorLatches").as_f64(), 1.0);
}

#[test]
fn stage_memory_and_net_alloc_b_separate_retained_stages_from_zero_net_churn() {
    let base = rune::time::now();
    // 1. Direct AttemptReducer exclusive per-stage accounting: Poll retains +64 KiB while Paint
    //    allocates and drops 128 KiB (0 net); Redraw exclusive stays 0/0.
    let mut reducer = crate::stages::AttemptReducer::default();
    let mut direct_kept: Vec<Vec<u8>> = Vec::with_capacity(2);
    reducer.on_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(1));
    reducer.on_stage_parts(t(base, 100), FrameStage::Poll, StageBoundary::Begin, Some(1));
    direct_kept.push(std::hint::black_box(Vec::with_capacity(64 * 1024)));
    reducer.on_stage_parts(t(base, 400), FrameStage::Poll, StageBoundary::End, Some(1));
    reducer.on_stage_parts(t(base, 500), FrameStage::Paint, StageBoundary::Begin, Some(1));
    drop(std::hint::black_box(Vec::<u8>::with_capacity(128 * 1024)));
    reducer.on_stage_parts(t(base, 900), FrameStage::Paint, StageBoundary::End, Some(1));
    reducer.on_stage_parts(t(base, 1_000), FrameStage::Redraw, StageBoundary::End, Some(1));

    let (_times, stage_alloc, ui_alloc) = reducer.take_for_encoded(1);
    let sa = stage_alloc.expect("stage alloc recorded with Counting allocator");
    let ua = ui_alloc.expect("ui alloc recorded with Counting allocator");
    assert_eq!(sa.get(FrameStage::Poll), (64 * 1024, 64 * 1024));
    assert_eq!(sa.get(FrameStage::Paint), (128 * 1024, 0));
    assert_eq!(sa.get(FrameStage::Redraw), (0, 0));
    assert_eq!(ua.alloc_bytes(), 192 * 1024);
    assert_eq!(ua.dealloc_bytes, 128 * 1024);
    assert_eq!(ua.net_bytes(), 64 * 1024);
    drop(direct_kept);

    // 2. Full WindowMonitor + ExportRing + rune.perf.v1 JSON export across drawn frames, an
    //    omitted quiet Unchanged attempt, and ring wrap-around (export_capacity = 2):
    //    Frame 10 (breach):  Poll retains +64 KiB, Paint churns 128 KiB (0 net).
    //    Frame 11 (quiet):   Unchanged < quiet_attempt_threshold_us, omitted from frames.rows,
    //                        Poll retains +16 KiB (still accumulated in cumulative stageMemory!).
    //    Frame 12 (calm):    View drops the 64 KiB buffer (0 gross, -64 KiB net).
    //    Frame 13 (calm):    Evicts Frame 10 from the 2-slot ring; stageMemory keeps Frame 10!
    let mut mon = WindowMonitor::new(MonitorConfig {
        work_budget: Duration::from_millis(5),
        export_capacity: 2,
        quiet_attempt_threshold_us: 1_000,
        ..Default::default()
    })
    .unwrap();
    mon.set_visible(true);
    mon.set_export_recording(true);

    let mut kept: Vec<Vec<u8>> = Vec::with_capacity(4);
    mon.observe_stage_parts(t(base, 2_000), FrameStage::Redraw, StageBoundary::Begin, Some(10));
    mon.observe_stage_parts(t(base, 2_100), FrameStage::Poll, StageBoundary::Begin, Some(10));
    kept.push(std::hint::black_box(Vec::with_capacity(64 * 1024)));
    mon.observe_stage_parts(t(base, 2_500), FrameStage::Poll, StageBoundary::End, Some(10));
    mon.observe_stage_parts(t(base, 2_600), FrameStage::Paint, StageBoundary::Begin, Some(10));
    drop(std::hint::black_box(Vec::<u8>::with_capacity(128 * 1024)));
    mon.observe_stage_parts(t(base, 3_000), FrameStage::Paint, StageBoundary::End, Some(10));
    mon.observe_stage_parts(t(base, 3_200), FrameStage::Redraw, StageBoundary::End, Some(10));
    mon.observe_encoded_parts(
        t(base, 3_200),
        10,
        FrameOutcome::Drawn,
        Some(6.0),
        Some(1.0),
        None,
        None,
    );

    // Quiet Unchanged attempt (100 us < 1,000 us threshold): omitted from frames.rows, counted in stageMemory.
    mon.observe_stage_parts(t(base, 10_000), FrameStage::Redraw, StageBoundary::Begin, Some(11));
    mon.observe_stage_parts(t(base, 10_010), FrameStage::Poll, StageBoundary::Begin, Some(11));
    kept.push(std::hint::black_box(Vec::with_capacity(16 * 1024)));
    mon.observe_stage_parts(t(base, 10_090), FrameStage::Poll, StageBoundary::End, Some(11));
    mon.observe_stage_parts(t(base, 10_100), FrameStage::Redraw, StageBoundary::End, Some(11));
    mon.observe_encoded_parts(t(base, 10_100), 11, FrameOutcome::Unchanged, None, None, None, None);

    // Frame 12: View drops the 64 KiB buffer (kept[0]) -> 0 gross, -64 KiB net.
    mon.observe_stage_parts(t(base, 20_000), FrameStage::Redraw, StageBoundary::Begin, Some(12));
    mon.observe_stage_parts(t(base, 20_100), FrameStage::View, StageBoundary::Begin, Some(12));
    drop(kept.remove(0));
    mon.observe_stage_parts(t(base, 20_400), FrameStage::View, StageBoundary::End, Some(12));
    mon.observe_stage_parts(t(base, 20_600), FrameStage::Redraw, StageBoundary::End, Some(12));
    mon.observe_encoded_parts(
        t(base, 20_600),
        12,
        FrameOutcome::Drawn,
        Some(1.0),
        Some(0.5),
        None,
        None,
    );

    // Pre-wrap check: frames.rows holds Frame 10 & Frame 12 with exact signed netAllocB.
    let pre_raw = mon
        .capture_export_at(t(base, 21_000), ExportMeta::default(), None, "active")
        .to_json_string();
    let pre = JsonParser::parse(&pre_raw).expect("valid pre-wrap RFC 8259 JSON");
    let cols: Vec<&str> = pre
        .get("frames")
        .get("cols")
        .as_arr()
        .iter()
        .map(Json::as_str)
        .collect();
    assert_eq!(cols.len(), 28);
    assert_eq!(cols[8], "allocB");
    assert_eq!(cols[26], "targetLagUs");
    assert_eq!(cols[27], "netAllocB");
    let pre_rows = pre.get("frames").get("rows").as_arr();
    assert_eq!(pre_rows.len(), 2);
    assert_eq!(pre_rows[0].as_arr()[8].as_f64(), (192 * 1024) as f64);
    assert_eq!(pre_rows[0].as_arr()[27].as_f64(), (64 * 1024) as f64);
    assert_eq!(pre_rows[1].as_arr()[8].as_f64(), 0.0);
    assert_eq!(pre_rows[1].as_arr()[27].as_f64(), -(64.0 * 1024.0));

    // Frame 13 wraps the 2-slot ExportRing, evicting Frame 10 from frames.rows.
    mon.observe_stage_parts(t(base, 30_000), FrameStage::Redraw, StageBoundary::Begin, Some(13));
    mon.observe_stage_parts(t(base, 30_200), FrameStage::Redraw, StageBoundary::End, Some(13));
    mon.observe_encoded_parts(
        t(base, 30_200),
        13,
        FrameOutcome::Drawn,
        Some(0.5),
        Some(0.2),
        None,
        None,
    );

    let raw = mon
        .capture_export_at(t(base, 31_000), ExportMeta::default(), None, "active")
        .to_json_string();
    let parsed = JsonParser::parse(&raw).expect("valid post-wrap RFC 8259 JSON");

    // Ring wrapped to [12, 13] and omitted quiet attempt 11, while spike 10 still keeps netAllocBytes.
    assert_eq!(parsed.get("frames").get("seqBase").as_f64(), 12.0);
    assert_eq!(parsed.get("frames").get("rows").as_arr().len(), 2);
    assert_eq!(parsed.get("summary").get("ring").get("omittedQuietAttempts").as_f64(), 1.0);
    let spikes = parsed.get("spikes").as_arr();
    assert_eq!(spikes.len(), 1);
    assert_eq!(spikes[0].get("allocBytes").as_f64(), (192 * 1024) as f64);
    assert_eq!(spikes[0].get("netAllocBytes").as_f64(), (64 * 1024) as f64);

    // summary.stageMemoryScope is explicitly "attempts": cumulative across wrapped Frame 10,
    // omitted quiet Frame 11 (+16 KiB Poll), and retained Frames 12..13!
    let summary = parsed.get("summary");
    assert_eq!(summary.get("stageMemoryScope").as_str(), "attempts");
    let sm = summary.get("stageMemory").as_arr();
    assert_eq!(sm.len(), 3);
    assert_eq!(sm[0].get("stage").as_str(), "poll");
    assert_eq!(sm[0].get("grossBytes").as_f64(), (80 * 1024) as f64);
    assert_eq!(sm[0].get("netBytes").as_f64(), (80 * 1024) as f64);
    assert_eq!(sm[1].get("stage").as_str(), "paint");
    assert_eq!(sm[1].get("grossBytes").as_f64(), (128 * 1024) as f64);
    assert_eq!(sm[1].get("netBytes").as_f64(), 0.0);
    assert_eq!(sm[2].get("stage").as_str(), "view");
    assert_eq!(sm[2].get("grossBytes").as_f64(), 0.0);
    assert_eq!(sm[2].get("netBytes").as_f64(), -(64.0 * 1024.0));
    drop(kept);

    // Control::Clear resets stageMemory so empty captures omit stageMemory & stageMemoryScope.
    mon.control(crate::Control::Clear, t(base, 32_000));
    let cleared = JsonParser::parse(
        &mon.capture_export_at(t(base, 32_100), ExportMeta::default(), None, "idle")
            .to_json_string(),
    )
    .expect("valid cleared JSON");
    assert!(
        !cleared.get("summary").as_obj().contains_key("stageMemory"),
        "empty stageMemory must be omitted after Clear"
    );
    assert!(
        !cleared.get("summary").as_obj().contains_key("stageMemoryScope"),
        "stageMemoryScope must be omitted when stageMemory is empty"
    );
}

#[test]
fn macos_footprint_json_omits_none_and_serializes_some() {
    let mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    let base = mon.capture_export_at(rune::time::now(), ExportMeta::default(), None, "idle");
    #[cfg(not(target_os = "macos"))]
    assert!(base.macos_footprint().is_none());
    let omitted = JsonParser::parse(&base.clone().with_macos_footprint(None).to_json_string()).unwrap();
    assert!(!omitted.get("memory").as_obj().contains_key("macosFootprint"));
    let fp = procwatch::MacosFootprint {
        phys_footprint_bytes: Some(42_000), complete: true, truncated: false,
        iosurface_bytes: 1_000, iokit_metal_bytes: 2_000, malloc_zones_bytes: 3_000,
        malloc_in_use_bytes: 4_000, malloc_allocated_bytes: 6_500, malloc_reserved_slack_bytes: 2_500,
        stacks_bytes: 5_000, dyld_data_dirty_bytes: 6_000, mapped_files_bytes: 7_000,
        other_anon_bytes: 8_000, metal_driver_allocated_bytes: None,
    };
    let parsed = JsonParser::parse(&base.clone().with_macos_footprint(Some(fp)).to_json_string()).unwrap();
    let m = parsed.get("memory").get("macosFootprint");
    assert_eq!(m.get("complete"), &Json::Bool(true));
    assert_eq!(m.get("truncated"), &Json::Bool(false));
    assert_eq!(m.get("vmRegionEstimate"), &Json::Bool(true));
    for (k, v) in [
        ("physFootprintBytes", 42_000.0), ("iosurfaceBytes", 1_000.0), ("iokitMetalBytes", 2_000.0),
        ("mallocZonesBytes", 3_000.0), ("mallocInUseBytes", 4_000.0), ("mallocAllocatedBytes", 6_500.0),
        ("mallocReservedSlackBytes", 2_500.0), ("stacksBytes", 5_000.0), ("dyldDataDirtyBytes", 6_000.0),
        ("mappedFilesBytes", 7_000.0), ("otherAnonBytes", 8_000.0),
    ] {
        assert_eq!(m.get(k).as_f64(), v, "key {k}");
    }
    assert!(!m.as_obj().contains_key("metalDriverAllocatedBytes"));
    let raw = base.with_macos_footprint(Some(fp)).with_metal_driver_allocated_bytes(9_000).to_json_string();
    let with_metal = JsonParser::parse(&raw).unwrap();
    assert_eq!(with_metal.get("memory").get("macosFootprint").get("metalDriverAllocatedBytes").as_f64(), 9_000.0);
}