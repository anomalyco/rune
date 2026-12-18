//! Unit tests verifying Chrome Trace export and `StageTimes` isolation for
//! `FrameObservation::Acquire` and `FrameObservation::PresentWorker` (`#9200`).

use std::time::Duration;

use rune::time::Instant;
use rune::{
    FrameAcquireTiming, FrameObservation, FrameStage, ObservationSpan, PresentWorkerTiming,
    StageBoundary,
};

use crate::export_tests::{Json, JsonParser};
use crate::{ChromeTraceRecorder, MonitorConfig, WindowMonitor};

fn t(base: Instant, ns: u64) -> Instant {
    base + Duration::from_nanos(ns)
}

#[test]
fn acquire_and_present_worker_export_on_separate_tracks_and_omit_missing_spans() {
    let base = rune::time::now();
    let mut rec = ChromeTraceRecorder::new(64);
    rec.set_recording(true);

    // Anchor timeline at t = 0 with Frame 2's Acquire stage [4ms, 9ms].
    rec.record_stage_parts(
        t(base, 0),
        FrameStage::Redraw,
        StageBoundary::Begin,
        Some(2),
    );
    rec.record_stage_parts(
        t(base, 4_000_000),
        FrameStage::Acquire,
        StageBoundary::Begin,
        Some(2),
    );
    rec.record_stage_parts(
        t(base, 9_000_000),
        FrameStage::Acquire,
        StageBoundary::End,
        Some(2),
    );
    rec.record_stage_parts(
        t(base, 12_000_000),
        FrameStage::Redraw,
        StageBoundary::End,
        Some(2),
    );

    // Frame 1's PresentWorker ran submit [1ms, 3ms] and present [3ms, 7ms], overlapping Frame 2's
    // UI-thread acquire_worker_wait [4ms, 7ms].
    rec.observe(FrameObservation::Acquire(&FrameAcquireTiming {
        seq: 2,
        waited_on_seq: Some(1),
        prev_worker_wait: Some(ObservationSpan {
            completed_at: t(base, 7_000_000),
            duration: Duration::from_millis(3),
        }),
        image_wait: Some(ObservationSpan {
            completed_at: t(base, 9_000_000),
            duration: Duration::from_millis(2),
        }),
    }));
    rec.observe(FrameObservation::PresentWorker(&PresentWorkerTiming {
        seq: 1,
        submit: Some(ObservationSpan {
            completed_at: t(base, 3_000_000),
            duration: Duration::from_millis(2),
        }),
        present: Some(ObservationSpan {
            completed_at: t(base, 7_000_000),
            duration: Duration::from_millis(4),
        }),
    }));

    // Frame 3 had no prior worker in flight and cross-session waited_on_seq must stay omitted.
    rec.observe(FrameObservation::Acquire(&FrameAcquireTiming {
        seq: 3,
        waited_on_seq: None,
        prev_worker_wait: None,
        image_wait: Some(ObservationSpan {
            completed_at: t(base, 14_000_000),
            duration: Duration::from_millis(1),
        }),
    }));
    // Frame 4 waited on an unobserved/cross-page worker and did not acquire an image.
    rec.observe(FrameObservation::Acquire(&FrameAcquireTiming {
        seq: 4,
        waited_on_seq: None,
        prev_worker_wait: Some(ObservationSpan {
            completed_at: t(base, 16_000_000),
            duration: Duration::from_millis(1),
        }),
        image_wait: None,
    }));
    // Frame 5 measured submit only; present stayed unknown (`None`).
    rec.observe(FrameObservation::PresentWorker(&PresentWorkerTiming {
        seq: 5,
        submit: Some(ObservationSpan {
            completed_at: t(base, 18_000_000),
            duration: Duration::from_micros(500),
        }),
        present: None,
    }));

    let root = JsonParser::parse(&rec.snapshot().to_json_string()).expect("valid JSON");
    let events = root.get("traceEvents").as_arr();

    let worker_meta = events
        .iter()
        .find(|e| {
            e.get("ph").as_str() == "M"
                && e.get("name").as_str() == "thread_name"
                && e.get("tid").as_f64() == 4.0
        })
        .expect("PresentWorker thread_name metadata");
    assert_eq!(
        worker_meta.get("args").get("name").as_str(),
        "PresentWorker"
    );

    let acq: Vec<&Json> = events
        .iter()
        .filter(|e| e.get("ph").as_str() == "X" && e.get("cat").as_str() == "frame.acquire")
        .collect();
    assert_eq!(acq.len(), 4);

    let f2_worker = acq
        .iter()
        .find(|e| {
            e.get("name").as_str() == "acquire_worker_wait"
                && e.get("args").get("seq").as_f64() == 2.0
        })
        .expect("f2 acquire_worker_wait");
    assert_eq!(f2_worker.get("tid").as_f64(), 1.0);
    assert_eq!(f2_worker.get("ts").as_f64(), 4_000.0);
    assert_eq!(f2_worker.get("dur").as_f64(), 3_000.0);
    assert_eq!(f2_worker.get("args").get("waited_on_seq").as_f64(), 1.0);

    let f2_image = acq
        .iter()
        .find(|e| {
            e.get("name").as_str() == "acquire_image_wait"
                && e.get("args").get("seq").as_f64() == 2.0
        })
        .expect("f2 acquire_image_wait");
    assert_eq!(f2_image.get("tid").as_f64(), 1.0);
    assert_eq!(f2_image.get("ts").as_f64(), 7_000.0);
    assert_eq!(f2_image.get("dur").as_f64(), 2_000.0);
    assert!(!f2_image.get("args").as_obj().contains_key("waited_on_seq"));

    // Frame 4 omitted waited_on_seq when None and omitted image_wait.
    let f4_worker = acq
        .iter()
        .find(|e| {
            e.get("name").as_str() == "acquire_worker_wait"
                && e.get("args").get("seq").as_f64() == 4.0
        })
        .expect("f4 acquire_worker_wait");
    assert!(!f4_worker.get("args").as_obj().contains_key("waited_on_seq"));
    assert!(
        !acq.iter()
            .any(|e| e.get("name").as_str() == "acquire_image_wait"
                && e.get("args").get("seq").as_f64() == 4.0)
    );
    assert!(
        !acq.iter()
            .any(|e| e.get("name").as_str() == "acquire_worker_wait"
                && e.get("args").get("seq").as_f64() == 3.0)
    );

    // Off-thread worker spans live on tid 4 ("PresentWorker"), never on tid 1 (UI).
    let worker_spans: Vec<&Json> = events
        .iter()
        .filter(|e| e.get("ph").as_str() == "X" && e.get("cat").as_str() == "gpu.present")
        .collect();
    assert_eq!(worker_spans.len(), 3);
    let f1_submit = worker_spans
        .iter()
        .find(|e| {
            e.get("name").as_str() == "present_worker_submit"
                && e.get("args").get("seq").as_f64() == 1.0
        })
        .expect("f1 submit");
    assert_eq!(f1_submit.get("tid").as_f64(), 4.0);
    assert_eq!(f1_submit.get("ts").as_f64(), 1_000.0);
    assert_eq!(f1_submit.get("dur").as_f64(), 2_000.0);

    let f1_present = worker_spans
        .iter()
        .find(|e| {
            e.get("name").as_str() == "present_worker_present"
                && e.get("args").get("seq").as_f64() == 1.0
        })
        .expect("f1 present");
    assert_eq!(f1_present.get("tid").as_f64(), 4.0);
    assert_eq!(f1_present.get("ts").as_f64(), 3_000.0);
    assert_eq!(f1_present.get("dur").as_f64(), 4_000.0);

    // Frame 5's unmeasured `present: None` must not be emitted.
    assert!(
        !worker_spans
            .iter()
            .any(|e| e.get("name").as_str() == "present_worker_present"
                && e.get("args").get("seq").as_f64() == 5.0)
    );

    // UI-only acquire traces must NOT emit an empty PresentWorker track (tid 4).
    let mut ui_only = ChromeTraceRecorder::new(16);
    ui_only.set_recording(true);
    ui_only.observe(FrameObservation::Acquire(&FrameAcquireTiming {
        seq: 0,
        waited_on_seq: None,
        prev_worker_wait: None,
        image_wait: Some(ObservationSpan {
            completed_at: t(base, 2_000_000),
            duration: Duration::from_millis(1),
        }),
    }));
    let ui_root = JsonParser::parse(&ui_only.snapshot().to_json_string()).expect("valid JSON");
    assert!(
        !ui_root
            .get("traceEvents")
            .as_arr()
            .iter()
            .any(|e| e.get("ph").as_str() == "M" && e.get("tid").as_f64() == 4.0),
        "no PresentWorker track metadata when zero worker spans exist"
    );

    // WindowMonitor keeps StageTimes unchanged and forwards events to its opt-in ChromeTraceRecorder.
    let mut mon = WindowMonitor::new(MonitorConfig::default()).expect("config");
    mon.set_trace_recording(true);
    mon.observe(FrameObservation::PresentWorker(&PresentWorkerTiming {
        seq: 9,
        submit: Some(ObservationSpan {
            completed_at: t(base, 5_000_000),
            duration: Duration::from_millis(1),
        }),
        present: None,
    }));
    assert_eq!(mon.capture_chrome_trace().event_count(), 1);
    assert_eq!(mon.snapshot(base).frames().count(), 0);
}

#[test]
fn unanchored_present_worker_spans_anchor_at_start_and_rebase_earlier_arrivals() {
    let base = rune::time::now();
    let mut rec = ChromeTraceRecorder::new(16);
    rec.set_recording(true);

    // No prior stage event: submit [1ms, 3ms) and present [3ms, 7ms) must not both start at 0.
    rec.observe(FrameObservation::PresentWorker(&PresentWorkerTiming {
        seq: 1,
        submit: Some(ObservationSpan {
            completed_at: t(base, 3_000_000),
            duration: Duration::from_millis(2),
        }),
        present: Some(ObservationSpan {
            completed_at: t(base, 7_000_000),
            duration: Duration::from_millis(4),
        }),
    }));

    let root = JsonParser::parse(&rec.snapshot().to_json_string()).expect("valid JSON");
    let spans: Vec<&Json> = root
        .get("traceEvents")
        .as_arr()
        .iter()
        .filter(|e| e.get("ph").as_str() == "X" && e.get("cat").as_str() == "gpu.present")
        .collect();
    assert_eq!(spans.len(), 2);
    let submit = spans
        .iter()
        .find(|e| e.get("name").as_str() == "present_worker_submit")
        .expect("submit");
    let present = spans
        .iter()
        .find(|e| e.get("name").as_str() == "present_worker_present")
        .expect("present");
    assert_eq!(submit.get("ts").as_f64(), 0.0);
    assert_eq!(submit.get("dur").as_f64(), 2_000.0);
    assert_eq!(present.get("ts").as_f64(), 2_000.0);
    assert_eq!(present.get("dur").as_f64(), 4_000.0);

    // When a later stage anchors first, an earlier off-thread span pair rebases cleanly.
    let mut rebased = ChromeTraceRecorder::new(16);
    rebased.set_recording(true);
    rebased.record_stage_parts(
        t(base, 4_000_000),
        FrameStage::Acquire,
        StageBoundary::Begin,
        Some(2),
    );
    rebased.observe(FrameObservation::PresentWorker(&PresentWorkerTiming {
        seq: 1,
        submit: Some(ObservationSpan {
            completed_at: t(base, 3_000_000),
            duration: Duration::from_millis(2),
        }),
        present: Some(ObservationSpan {
            completed_at: t(base, 7_000_000),
            duration: Duration::from_millis(4),
        }),
    }));
    rebased.record_stage_parts(
        t(base, 8_000_000),
        FrameStage::Acquire,
        StageBoundary::End,
        Some(2),
    );
    let r_root = JsonParser::parse(&rebased.snapshot().to_json_string()).expect("valid JSON");
    let r_events = r_root.get("traceEvents").as_arr();
    let r_submit = r_events
        .iter()
        .find(|e| e.get("name").as_str() == "present_worker_submit")
        .expect("rebased submit");
    let r_present = r_events
        .iter()
        .find(|e| e.get("name").as_str() == "present_worker_present")
        .expect("rebased present");
    let r_acq = r_events
        .iter()
        .find(|e| {
            e.get("ph").as_str() == "X"
                && e.get("cat").as_str() == "stage"
                && e.get("name").as_str() == "acquire"
        })
        .expect("rebased Acquire");
    assert_eq!(r_submit.get("ts").as_f64(), 0.0);
    assert_eq!(r_submit.get("dur").as_f64(), 2_000.0);
    assert_eq!(r_present.get("ts").as_f64(), 2_000.0);
    assert_eq!(r_present.get("dur").as_f64(), 4_000.0);
    assert_eq!(r_acq.get("ts").as_f64(), 3_000.0);
    assert_eq!(r_acq.get("dur").as_f64(), 4_000.0);
}
