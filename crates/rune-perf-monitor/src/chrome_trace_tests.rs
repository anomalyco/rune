//! Unit tests for the opt-in Chrome Trace Event JSON recorder and exporter (`{"traceEvents":[...]}`).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use rune::time::Instant;
use rune::{
    CompletedGpuTime, FrameCacheCounts, FrameGate, FrameGpuStats, FrameObservation, FrameOutcome,
    FrameSkip, FrameStage, GpuMeta, LayerTargetAllocEvent, PipelineBuildEvent, StageBoundary,
};
use rune_present::timing::encoded::FrameReports;
use rune_present::timing::stage::{
    HostObservability, ObservationRegistration, StageGuard, WindowObservability,
};

use crate::export_tests::{Json, JsonParser};
use crate::{
    ChromeTraceRecorder, Control, DEFAULT_TRACE_CAPACITY, MonitorConfig, WindowMonitor,
};

fn t(base: Instant, ns: u64) -> Instant {
    base + Duration::from_nanos(ns)
}

fn cache_counts(mh: u32, mm: u32, ph: u32, pm: u32) -> FrameCacheCounts {
    let mut c = FrameCacheCounts::default();
    (c.memo_hits, c.memo_misses, c.paint_hits, c.paint_misses) = (mh, mm, ph, pm);
    c
}

#[test]
fn disabled_recorder_allocates_nothing_and_ignores_observations() {
    let base = rune::time::now();
    let mut rec = ChromeTraceRecorder::with_default_capacity();
    assert!(!rec.is_recording());
    assert!(!rec.is_allocated());
    assert_eq!(rec.capacity(), DEFAULT_TRACE_CAPACITY);
    assert_eq!(rec.len(), 0);
    assert!(rec.is_empty());
    assert_eq!(rec.retained_bytes(), 0);

    rec.record_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(0));
    rec.record_stage_parts(t(base, 1_000_000), FrameStage::Redraw, StageBoundary::End, Some(0));
    rec.record_encoded_parts(
        t(base, 1_000_000),
        0,
        FrameOutcome::Drawn,
        None,
        Some(0.6),
        Some(0.4),
        Some(120.0),
        None,
        None,
        None,
    );
    rec.observe(FrameObservation::GpuTime(CompletedGpuTime {
        seq: 0,
        gpu_us: 750,
    }));

    assert!(!rec.is_allocated(), "disabled recorder must never allocate heap storage");
    assert_eq!(rec.len(), 0);
    assert_eq!(rec.dropped_events(), 0);
    assert_eq!(rec.retained_bytes(), 0);

    let export = rec.snapshot();
    assert_eq!(export.event_count(), 0);
    let parsed = JsonParser::parse(&export.to_json_string()).expect("valid JSON");
    assert_eq!(parsed.get("displayTimeUnit").as_str(), "ms");
    // Only UI process + thread metadata events, no GPU track when empty.
    assert_eq!(parsed.get("traceEvents").as_arr().len(), 3);
}

#[test]
fn nested_stages_gpu_time_and_encoded_export_valid_chrome_trace_json() {
    let base = rune::time::now();
    let mut rec = ChromeTraceRecorder::new(64);
    rec.set_recording(true);
    assert!(rec.is_allocated());

    let meta = GpuMeta {
        adapter_name: Arc::from("Adreno \"750\"\nTest"),
        vendor_id: 0x5143,
        device_id: 0x0750,
        backend: "vulkan",
        driver: Arc::from("Qualcomm"),
        driver_info: Arc::from("512.744"),
        surface_format: Arc::from("Rgba8UnormSrgb"),
        present_mode: "Fifo",
        frame_latency: 2,
        forces_whole_frames: false,
    };
    rec.observe(FrameObservation::GpuMeta(&meta));

    // Frame 0: nested Redraw -> Runtime -> Layout -> Text, then Encode, then FrameEncoded, then
    // async GpuTime arriving later and anchored to frame 0's encoded timestamp.
    rec.record_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(0));
    rec.record_stage_parts(t(base, 100_000), FrameStage::Runtime, StageBoundary::Begin, Some(0));
    rec.record_stage_parts(t(base, 200_000), FrameStage::Layout, StageBoundary::Begin, Some(0));
    rec.record_stage_parts(t(base, 250_500), FrameStage::Text, StageBoundary::Begin, Some(0));
    rec.record_stage_parts(t(base, 400_500), FrameStage::Text, StageBoundary::End, Some(0));
    rec.record_stage_parts(t(base, 600_000), FrameStage::Layout, StageBoundary::End, Some(0));
    rec.record_stage_parts(t(base, 1_100_000), FrameStage::Runtime, StageBoundary::End, Some(0));
    rec.record_stage_parts(t(base, 1_200_000), FrameStage::Encode, StageBoundary::Begin, Some(0));
    rec.record_stage_parts(t(base, 2_000_000), FrameStage::Encode, StageBoundary::End, Some(0));
    rec.record_stage_parts(t(base, 2_200_000), FrameStage::Redraw, StageBoundary::End, Some(0));
    rec.record_encoded_parts(
        t(base, 2_100_000),
        0,
        FrameOutcome::Drawn,
        None,
        Some(1.0),
        Some(0.8),
        Some(120.0),
        Some(Duration::from_micros(3_400)),
        Some(cache_counts(5, 1, 12, 3)),
        Some(FrameGpuStats::new(None, 18, 2, 100, Some("whole"))),
    );

    // Frame 1: skipped due to timeout + async GPU completion for frame 0 + inline GPU completion for frame 2.
    rec.record_encoded_parts(
        t(base, 10_000_000),
        1,
        FrameOutcome::Skipped,
        Some(FrameSkip::Timeout),
        None,
        None,
        Some(120.0),
        None,
        None,
        None,
    );
    rec.observe(FrameObservation::GpuTime(CompletedGpuTime {
        seq: 0,
        gpu_us: 1_450,
    }));
    rec.record_encoded_parts(
        t(base, 18_000_000),
        2,
        FrameOutcome::Drawn,
        None,
        Some(0.5),
        Some(0.4),
        Some(120.0),
        None,
        None,
        Some(FrameGpuStats::new(Some(640), 7, 1, 25, None)),
    );

    // Pausing recording retains captured events while rejecting further input.
    rec.set_recording(false);
    rec.observe(FrameObservation::GpuTime(CompletedGpuTime {
        seq: 99,
        gpu_us: 999,
    }));

    let export = rec
        .snapshot()
        .with_process_name("BooruApp")
        .with_thread_name("MainUI");
    assert_eq!(export.dropped_events(), 0);
    assert_eq!(export.gpu_meta().unwrap().vendor_id, 0x5143);

    let json_text = export.to_json_string();
    let root = JsonParser::parse(&json_text).expect("Chrome Trace JSON must parse cleanly");
    assert_eq!(root.get("displayTimeUnit").as_str(), "ms");
    assert_eq!(root.get("metadata").get("droppedEvents").as_f64(), 0.0);
    assert_eq!(root.get("metadata").get("capacity").as_f64(), 64.0);
    assert_eq!(
        root.get("metadata").get("gpu").get("adapterName").as_str(),
        "Adreno \"750\"\nTest"
    );
    assert_eq!(root.get("metadata").get("gpu").get("backend").as_str(), "vulkan");

    let events = root.get("traceEvents").as_arr();
    // 5 metadata events (process_name, UI thread_name/sort, GPU thread_name/sort) + 5 stages + 3 encoded + 2 gpu_frame = 15.
    assert_eq!(events.len(), 15, "unexpected traceEvents length: {json_text}");
    assert_eq!(events[0].get("ph").as_str(), "M");
    assert_eq!(events[0].get("args").get("name").as_str(), "BooruApp");
    assert_eq!(events[1].get("args").get("name").as_str(), "MainUI");
    assert_eq!(events[3].get("args").get("name").as_str(), "GPU");
    assert_eq!(events[3].get("tid").as_f64(), 2.0);

    // Stage nesting order: parent precedes child (redraw -> runtime -> layout -> text -> encode).
    let stage_names: Vec<&str> = events
        .iter()
        .filter(|e| e.get("ph").as_str() == "X" && e.get("cat").as_str() == "stage")
        .map(|e| e.get("name").as_str())
        .collect();
    assert_eq!(stage_names, vec!["redraw", "runtime", "layout", "text", "encode"]);

    // Verify sub-microsecond timestamp precision (250_500 ns -> 250.5 us, dur 150_000 ns -> 150 us).
    let text_ev = events
        .iter()
        .find(|e| e.get("name").as_str() == "text")
        .unwrap();
    assert_eq!(text_ev.get("ts").as_f64(), 250.5);
    assert_eq!(text_ev.get("dur").as_f64(), 150.0);
    assert_eq!(text_ev.get("args").get("seq").as_f64(), 0.0);

    // Verify frame 0 async GPU bar is anchored at frame 0's encoded timestamp (2100 us), not 10000 us.
    let gpu_events: Vec<&Json> = events
        .iter()
        .filter(|e| e.get("ph").as_str() == "X" && e.get("cat").as_str() == "gpu")
        .collect();
    assert_eq!(gpu_events.len(), 2);
    assert_eq!(gpu_events[0].get("tid").as_f64(), 2.0);
    assert_eq!(gpu_events[0].get("ts").as_f64(), 2_100.0);
    assert_eq!(gpu_events[0].get("dur").as_f64(), 1_450.0);
    assert_eq!(gpu_events[0].get("args").get("seq").as_f64(), 0.0);

    // Verify frame 2 inline GPU bar carries draw_calls / render_passes / damage_pct.
    assert_eq!(gpu_events[1].get("ts").as_f64(), 18_000.0);
    assert_eq!(gpu_events[1].get("dur").as_f64(), 640.0);
    assert_eq!(gpu_events[1].get("args").get("draw_calls").as_f64(), 7.0);
    assert_eq!(gpu_events[1].get("args").get("render_passes").as_f64(), 1.0);
    assert_eq!(gpu_events[1].get("args").get("damage_pct").as_f64(), 25.0);

    // Verify skipped frame includes skipped reason.
    let skip_ev = events
        .iter()
        .find(|e| {
            e.get("name").as_str() == "frame_encoded" && e.get("args").get("seq").as_f64() == 1.0
        })
        .unwrap();
    assert_eq!(skip_ev.get("args").get("outcome").as_str(), "skipped");
    assert_eq!(skip_ev.get("args").get("skipped").as_str(), "timeout");

    // Release frees all heap buffers.
    rec.release();
    assert!(!rec.is_allocated());
    assert_eq!(rec.retained_bytes(), 0);
}

#[test]
fn bounded_ring_evicts_oldest_events_without_unbalanced_slices() {
    let base = rune::time::now();
    let mut rec = ChromeTraceRecorder::new(4);
    rec.set_recording(true);

    for seq in 0..10u64 {
        let start = seq * 1_000_000;
        rec.record_stage_parts(t(base, start), FrameStage::Redraw, StageBoundary::Begin, Some(seq));
        rec.record_stage_parts(
            t(base, start + 500_000),
            FrameStage::Redraw,
            StageBoundary::End,
            Some(seq),
        );
    }

    assert_eq!(rec.len(), 4);
    assert_eq!(rec.dropped_events(), 6);

    let export = rec.snapshot();
    assert_eq!(export.event_count(), 4);
    assert_eq!(export.dropped_events(), 6);

    let root = JsonParser::parse(&export.to_json_string()).unwrap();
    let seqs: Vec<u64> = root
        .get("traceEvents")
        .as_arr()
        .iter()
        .filter(|e| e.get("ph").as_str() == "X")
        .map(|e| e.get("args").get("seq").as_f64() as u64)
        .collect();
    assert_eq!(seqs, vec![6, 7, 8, 9], "bounded ring must retain the newest 4 complete spans");
}

#[test]
fn interrupted_observation_unwinds_open_stages_and_emits_marker() {
    let base = rune::time::now();
    let mut rec = ChromeTraceRecorder::new(16);
    rec.set_recording(true);

    rec.record_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(0));
    rec.record_stage_parts(t(base, 100_000), FrameStage::Runtime, StageBoundary::Begin, Some(0));
    rec.observe(FrameObservation::Interrupted);
    // Late stray End after interruption must not emit a bogus span.
    rec.record_stage_parts(t(base, 500_000), FrameStage::Redraw, StageBoundary::End, Some(0));

    let root = JsonParser::parse(&rec.snapshot().to_json_string()).unwrap();
    let non_meta: Vec<&Json> = root
        .get("traceEvents")
        .as_arr()
        .iter()
        .filter(|e| e.get("ph").as_str() != "M")
        .collect();
    assert_eq!(non_meta.len(), 1);
    assert_eq!(non_meta[0].get("name").as_str(), "interrupted");
    assert_eq!(non_meta[0].get("ph").as_str(), "i");
}

#[test]
fn window_monitor_opt_in_trace_recording_integrates_with_live_frame_observations() {
    let mon = Rc::new(RefCell::new(
        WindowMonitor::new(MonitorConfig::default()).unwrap(),
    ));
    assert!(!mon.borrow().is_trace_recording());
    assert!(!mon.borrow().is_trace_ring_allocated());
    let baseline_bytes = mon.borrow().retained_bytes();

    let gate: FrameGate = mon.borrow().gate();
    let mon_obs = Rc::clone(&mon);
    let obs = HostObservability::new(
        WindowObservability {
            on_frame_observation: Some(ObservationRegistration {
                gate: gate.clone(),
                hook: Box::new(move |ev| mon_obs.borrow_mut().observe(ev)),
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
    // Trace recording still disabled: zero trace allocation even while WindowMonitor is visible.
    {
        let mut scope = obs.enter_frame(&mut reports);
        let saved = scope.saved_attempt();
        {
            let _rt = StageGuard::enter(FrameStage::Runtime);
        }
        scope.end();
        let now = rune::time::now();
        reports.drawn(Some(now), None, now, 0.4);
        reports.end_attempt(saved);
    }
    assert!(!mon.borrow().is_trace_ring_allocated());
    assert_eq!(mon.borrow().trace_event_count(), 0);

    // Opt in to Chrome Trace recording.
    mon.borrow_mut().set_trace_recording_with_capacity(true, 128);
    assert!(mon.borrow().is_trace_recording());
    assert!(mon.borrow().is_trace_ring_allocated());
    assert!(mon.borrow().retained_bytes() > baseline_bytes);

    // Frame 1: drawn with nested Runtime + Encode stages.
    {
        let mut scope = obs.enter_frame(&mut reports);
        let saved = scope.saved_attempt();
        {
            let _rt = StageGuard::enter(FrameStage::Runtime);
            let _enc = StageGuard::enter(FrameStage::Encode);
        }
        scope.end();
        let now = rune::time::now();
        reports.drawn(Some(now), None, now, 0.7);
        reports.end_attempt(saved);
    }
    // Frame 2: async GPU completion for frame 1 arrives and correlates to frame 1's timestamp.
    {
        let mut scope = obs.enter_frame(&mut reports);
        let saved = scope.saved_attempt();
        scope.end();
        reports.deliver_gpu_time(CompletedGpuTime {
            seq: 1,
            gpu_us: 900,
        });
        let now = rune::time::now();
        reports.drawn(Some(now), None, now, 0.3);
        reports.end_attempt(saved);
    }

    assert!(mon.borrow().trace_event_count() >= 4);
    let export = mon.borrow().capture_chrome_trace();
    let root = JsonParser::parse(&export.to_json_string()).expect("valid Chrome Trace JSON");
    let names: Vec<&str> = root
        .get("traceEvents")
        .as_arr()
        .iter()
        .filter(|e| e.get("ph").as_str() != "M")
        .map(|e| e.get("name").as_str())
        .collect();
    assert!(names.contains(&"redraw"), "expected redraw span: {names:?}");
    assert!(names.contains(&"runtime"), "expected runtime span: {names:?}");
    assert!(names.contains(&"encode"), "expected encode span: {names:?}");
    assert!(names.contains(&"frame_encoded"), "expected frame_encoded marker: {names:?}");
    assert!(names.contains(&"gpu_frame"), "expected gpu_frame span: {names:?}");

    // Freeze stops further trace events; Clear empties retained events; Release drops heap buffer.
    let frozen_at = rune::time::now();
    mon.borrow_mut().control(Control::Freeze, frozen_at);
    let count_at_freeze = mon.borrow().trace_event_count();
    mon.borrow_mut().observe(FrameObservation::GpuTime(CompletedGpuTime {
        seq: 5,
        gpu_us: 500,
    }));
    assert_eq!(mon.borrow().trace_event_count(), count_at_freeze);

    mon.borrow_mut().control(Control::Clear, frozen_at);
    assert_eq!(mon.borrow().trace_event_count(), 0);

    mon.borrow_mut().release_trace_ring();
    assert!(!mon.borrow().is_trace_recording());
    assert!(!mon.borrow().is_trace_ring_allocated());
}

#[test]
fn hidden_window_monitor_engages_and_releases_producer_gate_for_trace_recording() {
    let mon = Rc::new(RefCell::new(
        WindowMonitor::new(MonitorConfig::default()).unwrap(),
    ));
    let gate = mon.borrow().gate();
    assert!(!gate.enabled(), "hidden monitor with trace off must keep gate disabled");

    // Zero-capacity trace must not engage the producer gate.
    mon.borrow_mut().set_trace_recording_with_capacity(true, 0);
    assert!(!mon.borrow().is_trace_recording());
    assert!(!gate.enabled());

    let mon_obs = Rc::clone(&mon);
    let obs = HostObservability::new(
        WindowObservability {
            on_frame_observation: Some(ObservationRegistration {
                gate: gate.clone(),
                hook: Box::new(move |ev| mon_obs.borrow_mut().observe(ev)),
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

    // Enabling trace recording while hidden engages the producer gate and captures live frames.
    mon.borrow_mut().set_trace_recording_with_capacity(true, 64);
    assert!(mon.borrow().is_trace_recording());
    assert!(gate.enabled(), "active trace recording must engage producer gate while hidden");

    {
        let mut scope = obs.enter_frame(&mut reports);
        let saved = scope.saved_attempt();
        {
            let _rt = StageGuard::enter(FrameStage::Runtime);
        }
        scope.end();
        let now = rune::time::now();
        reports.drawn(Some(now), None, now, 0.5);
        reports.end_attempt(saved);
    }
    assert!(mon.borrow().trace_event_count() >= 3);

    // Stopping trace recording while hidden releases the producer gate while retaining the trace.
    mon.borrow_mut().set_trace_recording(false);
    assert!(!gate.enabled(), "stopping trace recording while hidden must release gate");
    assert!(mon.borrow().trace_event_count() >= 3);

    // Re-enabling then releasing the trace ring also releases the gate.
    mon.borrow_mut().set_trace_recording_with_capacity(true, 64);
    assert!(gate.enabled());
    mon.borrow_mut().release_trace_ring();
    assert!(!gate.enabled());

    // When overlay is visible, stopping trace recording keeps gate active; hiding overlay while
    // trace is still recording keeps gate active; Freeze disables and Resume restores gate.
    mon.borrow_mut().set_visible(true);
    mon.borrow_mut().set_trace_recording_with_capacity(true, 64);
    assert!(gate.enabled());
    mon.borrow_mut().set_trace_recording(false);
    assert!(gate.enabled(), "visible overlay keeps gate enabled after trace stops");
    mon.borrow_mut().set_trace_recording_with_capacity(true, 64);
    mon.borrow_mut().set_visible(false);
    assert!(gate.enabled(), "active trace keeps gate enabled after overlay hides");

    let now = rune::time::now();
    mon.borrow_mut().control(Control::Freeze, now);
    assert!(!gate.enabled(), "freezing monitor disables gate even while trace is set");
    mon.borrow_mut().control(Control::Resume, now);
    assert!(gate.enabled(), "resuming monitor re-engages gate while trace is still active");
}

#[test]
fn unmatched_gpu_time_is_dropped_and_counted_never_fabricated() {
    let base = rune::time::now();
    let mut rec = ChromeTraceRecorder::new(32);
    rec.set_recording(true);

    // Unmatched GpuTime before any encoded frame.
    rec.observe(FrameObservation::GpuTime(CompletedGpuTime {
        seq: 42,
        gpu_us: 1_200,
    }));
    // Encode frame 0, then feed an unmatched GpuTime for unrelated frame 99.
    rec.record_encoded_parts(
        t(base, 5_000_000),
        0,
        FrameOutcome::Drawn,
        None,
        Some(0.5),
        Some(0.3),
        Some(60.0),
        None,
        None,
        None,
    );
    rec.observe(FrameObservation::GpuTime(CompletedGpuTime {
        seq: 99,
        gpu_us: 888,
    }));

    assert_eq!(rec.unmatched_gpu_times(), 2);
    assert_eq!(rec.len(), 1, "only frame 0 encoded marker must be recorded");

    let export = rec.snapshot();
    assert_eq!(export.unmatched_gpu_times(), 2);
    let root = JsonParser::parse(&export.to_json_string()).expect("valid JSON");
    assert_eq!(root.get("metadata").get("unmatchedGpuTimes").as_f64(), 2.0);

    let gpu_events: Vec<&Json> = root
        .get("traceEvents")
        .as_arr()
        .iter()
        .filter(|e| e.get("ph").as_str() == "X" && e.get("cat").as_str() == "gpu")
        .collect();
    assert!(gpu_events.is_empty(), "unmatched GPU samples must never be fabricated onto unrelated frames");
    assert!(
        !root
            .get("traceEvents")
            .as_arr()
            .iter()
            .any(|e| e.get("tid").as_f64() == 2.0),
        "no GPU track metadata should be emitted when zero GPU bars exist"
    );
}

#[test]
fn pipeline_build_events_export_on_ui_and_effect_warm_tracks() {
    let base = rune::time::now();
    let mut rec = ChromeTraceRecorder::new(64);
    rec.set_recording(true);

    // Anchor timeline at t = 0 with a Redraw stage.
    rec.record_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(0));
    rec.observe(FrameObservation::PipelineBuilt(&PipelineBuildEvent {
        key: "uber",
        completed_at: t(base, 5_000_000),
        duration: Duration::from_millis(2),
        warm_thread: false,
        precompiled: true,
        seq: Some(0),
    }));
    rec.observe(FrameObservation::PipelineBuilt(&PipelineBuildEvent {
        key: "layer gaussian",
        completed_at: t(base, 8_000_000),
        duration: Duration::from_micros(1_500),
        warm_thread: true,
        precompiled: false,
        seq: None,
    }));
    rec.record_stage_parts(t(base, 10_000_000), FrameStage::Redraw, StageBoundary::End, Some(0));

    let root = JsonParser::parse(&rec.snapshot().to_json_string()).expect("valid JSON");
    let events = root.get("traceEvents").as_arr();

    // EffectWarm track metadata (tid 3) must be emitted when warm_thread builds exist.
    let warm_meta = events
        .iter()
        .find(|e| e.get("ph").as_str() == "M" && e.get("name").as_str() == "thread_name" && e.get("tid").as_f64() == 3.0)
        .expect("EffectWarm thread_name metadata");
    assert_eq!(warm_meta.get("args").get("name").as_str(), "EffectWarm");

    let pipes: Vec<&Json> = events
        .iter()
        .filter(|e| e.get("ph").as_str() == "X" && e.get("cat").as_str() == "gpu.pipeline")
        .collect();
    assert_eq!(pipes.len(), 2);

    let ui_pipe = pipes.iter().find(|e| e.get("name").as_str() == "uber").expect("uber span");
    assert_eq!(ui_pipe.get("ph").as_str(), "X");
    assert_eq!(ui_pipe.get("tid").as_f64(), 1.0);
    assert_eq!(ui_pipe.get("ts").as_f64(), 3_000.0);
    assert_eq!(ui_pipe.get("dur").as_f64(), 2_000.0);
    assert_eq!(ui_pipe.get("args").get("key").as_str(), "uber");
    assert!(!ui_pipe.get("args").get("warm_thread").as_bool());
    assert!(ui_pipe.get("args").get("precompiled").as_bool());
    assert_eq!(ui_pipe.get("args").get("seq").as_f64(), 0.0);

    let warm_pipe = pipes
        .iter()
        .find(|e| e.get("name").as_str() == "layer gaussian")
        .expect("warm span");
    assert_eq!(warm_pipe.get("ph").as_str(), "X");
    assert_eq!(warm_pipe.get("tid").as_f64(), 3.0);
    assert_eq!(warm_pipe.get("ts").as_f64(), 6_500.0);
    assert_eq!(warm_pipe.get("dur").as_f64(), 1_500.0);
    assert!(warm_pipe.get("args").get("warm_thread").as_bool());
    assert!(!warm_pipe.get("args").get("precompiled").as_bool());
    assert!(!warm_pipe.get("args").as_obj().contains_key("seq"));

    // UI-only pipeline builds must NOT emit an empty EffectWarm track (tid 3).
    let mut ui_only = ChromeTraceRecorder::new(16);
    ui_only.set_recording(true);
    ui_only.observe(FrameObservation::PipelineBuilt(&PipelineBuildEvent {
        key: "element shader",
        completed_at: t(base, 1_000_000),
        duration: Duration::from_micros(500),
        warm_thread: false,
        precompiled: false,
        seq: Some(1),
    }));
    let ui_root = JsonParser::parse(&ui_only.snapshot().to_json_string()).expect("valid JSON");
    assert!(
        !ui_root
            .get("traceEvents")
            .as_arr()
            .iter()
            .any(|e| e.get("tid").as_f64() == 3.0),
        "no EffectWarm track metadata should be emitted without warm_thread builds"
    );
}

#[test]
fn delayed_warm_thread_delivery_preserves_original_completion_timestamp() {
    let base = rune::time::now();
    let mut rec = ChromeTraceRecorder::new(64);
    rec.set_recording(true);

    // Frame 0 anchors the trace epoch at t = 0..16 ms, followed by Frame 3 at t = 50..66 ms.
    rec.record_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(0));
    rec.record_stage_parts(t(base, 16_000_000), FrameStage::Redraw, StageBoundary::End, Some(0));
    rec.record_stage_parts(t(base, 50_000_000), FrameStage::Redraw, StageBoundary::Begin, Some(3));
    rec.record_stage_parts(t(base, 66_000_000), FrameStage::Redraw, StageBoundary::End, Some(3));

    // Warm build actually finished at t = 9 ms (taking 3 ms => [6 ms, 9 ms]), delivered late
    // after Frame 3 via `observe` — must NOT shift to t = 66 ms or current wall clock.
    rec.observe(FrameObservation::PipelineBuilt(&PipelineBuildEvent {
        key: "backdrop blur",
        completed_at: t(base, 9_000_000),
        duration: Duration::from_millis(3),
        warm_thread: true,
        precompiled: false,
        seq: None,
    }));

    let root = JsonParser::parse(&rec.snapshot().to_json_string()).expect("valid JSON");
    let spans: Vec<&Json> = root
        .get("traceEvents")
        .as_arr()
        .iter()
        .filter(|e| e.get("ph").as_str() == "X")
        .collect();
    assert_eq!(spans.len(), 3);
    // Chronological order: Frame 0 (ts=0), EffectWarm backdrop blur (ts=6_000), Frame 3 (ts=50_000).
    assert_eq!(spans[0].get("name").as_str(), "redraw");
    assert_eq!(spans[0].get("ts").as_f64(), 0.0);
    assert_eq!(spans[1].get("name").as_str(), "backdrop blur");
    assert_eq!(spans[1].get("cat").as_str(), "gpu.pipeline");
    assert_eq!(spans[1].get("tid").as_f64(), 3.0);
    assert_eq!(spans[1].get("ts").as_f64(), 6_000.0);
    assert_eq!(spans[1].get("dur").as_f64(), 3_000.0);
    assert_eq!(spans[2].get("name").as_str(), "redraw");
    assert_eq!(spans[2].get("ts").as_f64(), 50_000.0);
}

#[test]
fn layer_target_alloc_events_export_pool_miss_and_reuse_metadata() {
    let base = rune::time::now();
    let mut rec = ChromeTraceRecorder::new(32);
    rec.set_recording(true);

    rec.record_layer_target_alloc_at(
        t(base, 2_000_000),
        &LayerTargetAllocEvent {
            size: (512, 256),
            format: "Bgra8UnormSrgb",
            bytes: 512 * 256 * 4,
            reused_pool: false,
            seq: Some(1),
        },
    );
    rec.record_layer_target_alloc_at(
        t(base, 4_500_000),
        &LayerTargetAllocEvent {
            size: (256, 128),
            format: "Rgba16Float",
            bytes: 256 * 128 * 8,
            reused_pool: true,
            seq: Some(2),
        },
    );

    let root = JsonParser::parse(&rec.snapshot().to_json_string()).expect("valid JSON");
    let layer_evs: Vec<&Json> = root
        .get("traceEvents")
        .as_arr()
        .iter()
        .filter(|e| e.get("ph").as_str() == "i" && e.get("cat").as_str() == "gpu.layer")
        .collect();
    assert_eq!(layer_evs.len(), 2);

    assert_eq!(layer_evs[0].get("name").as_str(), "layer_target_alloc");
    assert_eq!(layer_evs[0].get("ph").as_str(), "i");
    assert_eq!(layer_evs[0].get("s").as_str(), "t");
    assert_eq!(layer_evs[0].get("tid").as_f64(), 1.0);
    assert_eq!(layer_evs[0].get("ts").as_f64(), 0.0);
    assert_eq!(layer_evs[0].get("args").get("width").as_f64(), 512.0);
    assert_eq!(layer_evs[0].get("args").get("height").as_f64(), 256.0);
    assert_eq!(layer_evs[0].get("args").get("format").as_str(), "Bgra8UnormSrgb");
    assert_eq!(layer_evs[0].get("args").get("bytes").as_f64(), 524_288.0);
    assert!(!layer_evs[0].get("args").get("reused_pool").as_bool());
    assert_eq!(layer_evs[0].get("args").get("seq").as_f64(), 1.0);

    assert_eq!(layer_evs[1].get("name").as_str(), "layer_target_reuse");
    assert_eq!(layer_evs[1].get("ts").as_f64(), 2_500.0);
    assert_eq!(layer_evs[1].get("args").get("format").as_str(), "Rgba16Float");
    assert_eq!(layer_evs[1].get("args").get("bytes").as_f64(), 262_144.0);
    assert!(layer_evs[1].get("args").get("reused_pool").as_bool());
    assert_eq!(layer_evs[1].get("args").get("seq").as_f64(), 2.0);
}

#[test]
fn disabled_recorder_skips_pipeline_and_layer_build_events_without_allocating() {
    let mut rec = ChromeTraceRecorder::with_default_capacity();
    let pipe = PipelineBuildEvent {
        key: "uber",
        completed_at: rune::time::now(),
        duration: Duration::from_millis(1),
        warm_thread: false,
        precompiled: true,
        seq: Some(0),
    };
    let layer = LayerTargetAllocEvent {
        size: (128, 128),
        format: "Bgra8UnormSrgb",
        bytes: 65_536,
        reused_pool: false,
        seq: Some(0),
    };
    rec.observe(FrameObservation::PipelineBuilt(&pipe));
    rec.observe(FrameObservation::LayerTargetAllocated(&layer));
    assert!(!rec.is_allocated());
    assert!(rec.is_empty());
    assert_eq!(rec.retained_bytes(), 0);
}

#[test]
fn window_monitor_records_pipeline_and_layer_events_into_chrome_trace() {
    let mon = Rc::new(RefCell::new(
        WindowMonitor::new(MonitorConfig::default()).unwrap(),
    ));
    let gate: FrameGate = mon.borrow().gate();
    let mon_obs = Rc::clone(&mon);
    let obs = HostObservability::new(
        WindowObservability {
            on_frame_observation: Some(ObservationRegistration {
                gate,
                hook: Box::new(move |ev| mon_obs.borrow_mut().observe(ev)),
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

    mon.borrow_mut().set_trace_recording_with_capacity(true, 64);

    {
        let mut scope = obs.enter_frame(&mut reports);
        let saved = scope.saved_attempt();
        rune_present::timing::stage::emit_pipeline_built(PipelineBuildEvent {
            key: "element shader",
            completed_at: rune::time::now(),
            duration: Duration::from_micros(450),
            warm_thread: false,
            precompiled: false,
            seq: None,
        });
        rune_present::timing::stage::emit_layer_target_allocated(LayerTargetAllocEvent {
            size: (320, 180),
            format: "Bgra8UnormSrgb",
            bytes: 320 * 180 * 4,
            reused_pool: false,
            seq: None,
        });
        scope.end();
        obs.observation_slot()
            .expect("observation slot")
            .deliver_pipeline_built(&PipelineBuildEvent {
                key: "backdrop blur",
                completed_at: rune::time::now(),
                duration: Duration::from_micros(900),
                warm_thread: true,
                precompiled: true,
                seq: None,
            });
        let now = rune::time::now();
        reports.drawn(Some(now), None, now, 0.4);
        reports.end_attempt(saved);
    }

    let root = JsonParser::parse(&mon.borrow().capture_chrome_trace().to_json_string())
        .expect("valid JSON");
    let evs = root.get("traceEvents").as_arr();
    assert!(evs.iter().any(|e| e.get("ph").as_str() == "X"
        && e.get("cat").as_str() == "gpu.pipeline"
        && e.get("name").as_str() == "element shader"
        && e.get("tid").as_f64() == 1.0));
    assert!(evs.iter().any(|e| e.get("ph").as_str() == "X"
        && e.get("cat").as_str() == "gpu.pipeline"
        && e.get("name").as_str() == "backdrop blur"
        && e.get("tid").as_f64() == 3.0));
    assert!(evs.iter().any(|e| e.get("ph").as_str() == "i"
        && e.get("cat").as_str() == "gpu.layer"
        && e.get("name").as_str() == "layer_target_alloc"
        && e.get("args").get("bytes").as_f64() == (320 * 180 * 4) as f64));
}

#[test]
fn inline_and_duplicate_gpu_times_do_not_emit_duplicate_spans_and_wrap_takes_newest() {
    let base = rune::time::now();
    let mut rec = ChromeTraceRecorder::new(64);
    rec.set_recording(true);

    // Drawn seq 1 already carries inline gpu_us, so no async anchor may be buffered.
    rec.record_encoded_parts(
        t(base, 1_000_000),
        1,
        FrameOutcome::Drawn,
        None,
        Some(0.4),
        Some(0.2),
        Some(120.0),
        None,
        None,
        Some(FrameGpuStats::new(Some(640), 4, 1, 20, None)),
    );
    rec.observe(FrameObservation::GpuTime(CompletedGpuTime { seq: 1, gpu_us: 900 }));
    assert_eq!(rec.unmatched_gpu_times(), 1);

    // Drawn seq 2 awaits async GpuTime: first consumes anchor, duplicate is counted unmatched.
    rec.record_encoded_parts(
        t(base, 2_000_000),
        2,
        FrameOutcome::Drawn,
        None,
        Some(0.4),
        Some(0.2),
        Some(120.0),
        None,
        None,
        Some(FrameGpuStats::new(None, 8, 2, 50, None)),
    );
    rec.observe(FrameObservation::GpuTime(CompletedGpuTime { seq: 2, gpu_us: 1_200 }));
    assert_eq!(rec.unmatched_gpu_times(), 1);
    rec.observe(FrameObservation::GpuTime(CompletedGpuTime { seq: 2, gpu_us: 1_500 }));
    assert_eq!(rec.unmatched_gpu_times(), 2);

    // Undrawn seq 3 never buffers an async GPU anchor.
    rec.record_encoded_parts(
        t(base, 3_000_000),
        3,
        FrameOutcome::Skipped,
        Some(FrameSkip::Timeout),
        None,
        None,
        Some(120.0),
        None,
        None,
        None,
    );
    rec.observe(FrameObservation::GpuTime(CompletedGpuTime { seq: 3, gpu_us: 500 }));
    assert_eq!(rec.unmatched_gpu_times(), 3);

    let root = JsonParser::parse(&rec.snapshot().to_json_string()).expect("valid JSON");
    let gpu: Vec<(f64, f64)> = root
        .get("traceEvents")
        .as_arr()
        .iter()
        .filter(|e| e.get("ph").as_str() == "X" && e.get("cat").as_str() == "gpu")
        .map(|e| (e.get("args").get("seq").as_f64(), e.get("dur").as_f64()))
        .collect();
    assert_eq!(gpu, vec![(1.0, 640.0), (2.0, 1_200.0)]);

    // Wrap the 64-slot ring so an older seq 7 sits at index 10 and a newer seq 7 sits at index 2.
    let mut wrap = ChromeTraceRecorder::new(256);
    wrap.set_recording(true);
    for i in 0..10u64 {
        wrap.record_encoded_parts(
            t(base, i * 1_000_000),
            1_000 + i,
            FrameOutcome::Drawn,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        );
    }
    wrap.record_encoded_parts(
        t(base, 10_000_000),
        7,
        FrameOutcome::Drawn,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    );
    for i in 0..55u64 {
        wrap.record_encoded_parts(
            t(base, (11 + i) * 1_000_000),
            2_000 + i,
            FrameOutcome::Drawn,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        );
    }
    wrap.record_encoded_parts(
        t(base, 90_000_000),
        7,
        FrameOutcome::Drawn,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    );
    wrap.observe(FrameObservation::GpuTime(CompletedGpuTime { seq: 7, gpu_us: 333 }));
    assert_eq!(wrap.unmatched_gpu_times(), 0);
    // Duplicate GpuTime must not match the older superseded seq 7 slot left behind at index 10.
    wrap.observe(FrameObservation::GpuTime(CompletedGpuTime { seq: 7, gpu_us: 444 }));
    assert_eq!(wrap.unmatched_gpu_times(), 1);
    let wroot = JsonParser::parse(&wrap.snapshot().to_json_string()).expect("valid JSON");
    let wgpu: Vec<&Json> = wroot
        .get("traceEvents")
        .as_arr()
        .iter()
        .filter(|e| e.get("ph").as_str() == "X" && e.get("cat").as_str() == "gpu")
        .collect();
    assert_eq!(wgpu.len(), 1);
    assert_eq!(wgpu[0].get("ts").as_f64(), 90_000.0);
    assert_eq!(wgpu[0].get("dur").as_f64(), 333.0);
}
