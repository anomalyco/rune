use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Duration;

use rune::time::Instant;
use rune::{FrameObservation, FrameOutcome, FrameStage, StageBoundary};

use super::*;
use crate::export_tests::{Json, JsonParser};

fn t(base: Instant, us: u64) -> Instant { base + Duration::from_micros(us) }
fn tn(base: Instant, ns: u64) -> Instant { base + Duration::from_nanos(ns) }
fn assert_send_sync<T: Send + Sync>() {}
fn assert_send_sync_static<T: Send + Sync + 'static>() {}

#[test]
fn thread_safety_frame_size_and_table_validation() {
    assert_send_sync::<WindowMonitor>();
    assert_send_sync::<HostSpanHandle>();
    assert_send_sync_static::<CaptureExport>();
    assert!(
        std::mem::size_of::<ExportFrame>() <= 184,
        "ExportFrame grew to {} bytes",
        std::mem::size_of::<ExportFrame>()
    );
    assert_eq!(STAGE_NAMES.len(), EXPORT_STAGE_COUNT);
    assert_eq!(STAGE_NAMES[EXPORT_STAGE_COUNT - 1], "other");

    assert!(HostSpanId::new(0).is_some());
    assert!(HostSpanId::new((MAX_HOST_SPANS - 1) as u8).is_some());
    assert!(HostSpanId::new(MAX_HOST_SPANS as u8).is_none());
    assert_eq!(HostSpanTable::new(&[]), Err(HostSpanError::EmptyTable));
    assert_eq!(HostSpanTable::new(&["ok", ""]), Err(HostSpanError::EmptyName { index: 1 }));
    assert_eq!(
        HostSpanTable::new(&["a", "b", "a"]),
        Err(HostSpanError::DuplicateName { first: 0, duplicate: 2 })
    );
    static TOO_MANY: [&str; 17] = [
        "s0", "s1", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9", "s10", "s11", "s12", "s13",
        "s14", "s15", "s16",
    ];
    assert_eq!(
        HostSpanTable::new(&TOO_MANY),
        Err(HostSpanError::TooManySpans { count: 17, max: MAX_HOST_SPANS })
    );
    let table = HostSpanTable::new(&["servers.runtime", "run_per_server"]).unwrap();
    assert_eq!(table.names(), &["servers.runtime", "run_per_server"]);
}

#[test]
fn exclusive_parent_child_and_reentrant_host_span_subtraction() {
    let table = HostSpanTable::new(&["servers.runtime", "run_per_server", "plugins.poll"]).unwrap();
    let (s_srv, s_per, s_plug) = (
        HostSpanId::new(0).unwrap(),
        HostSpanId::new(1).unwrap(),
        HostSpanId::new(2).unwrap(),
    );

    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap().with_host_span_table(table);
    mon.set_visible(true);
    let spans = mon.host_spans();
    assert!(!spans.is_accum_allocated(), "scratch accumulator must be lazily allocated");
    let base = rune::time::now();

    mon.observe_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(1));
    mon.observe_stage_parts(t(base, 100), FrameStage::Runtime, StageBoundary::Begin, Some(1));

    let res = spans.record_host_span_at(s_srv, t(base, 150), t(base, 950), || {
        spans.record_host_span_at(s_per, t(base, 250), t(base, 450), || {
            spans.record_host_span_at(s_srv, t(base, 300), t(base, 380), || {})
        });
        spans.record_host_span_at(s_plug, t(base, 600), t(base, 750), || 42)
    });
    assert_eq!(res, 42);
    assert!(spans.is_accum_allocated());

    mon.observe_stage_parts(t(base, 1_000), FrameStage::Runtime, StageBoundary::End, Some(1));
    mon.observe_stage_parts(t(base, 1_100), FrameStage::Redraw, StageBoundary::End, Some(1));
    mon.observe_encoded_parts(t(base, 1_100), 1, FrameOutcome::Drawn, Some(0.9), Some(0.2), None, None);

    let HostAttribution::Available(sum) = mon.last_host_attribution().unwrap() else {
        panic!("expected Available host attribution");
    };
    let entries = sum.entries();
    assert_eq!(entries.len(), 3);
    assert_eq!((entries[0].span_id, entries[0].us), (0, 530));
    assert_eq!((entries[1].span_id, entries[1].us), (2, 150));
    assert_eq!((entries[2].span_id, entries[2].us), (1, 120));
    assert_eq!(sum.runtime_attributed_us(), 800);
    assert_eq!(sum.runtime_attributed_ns, 800_000);
    assert_eq!(sum.omitted_us, 0);

    // release_export_ring frees idle scratch accumulator.
    mon.release_export_ring();
    assert!(!spans.is_accum_allocated());

    // set_host_span_table(empty) also frees scratch.
    mon.observe_stage_parts(t(base, 2_000), FrameStage::Redraw, StageBoundary::Begin, Some(2));
    spans.record_host_span_at(s_srv, t(base, 2_010), t(base, 2_050), || {});
    mon.observe_stage_parts(t(base, 2_100), FrameStage::Redraw, StageBoundary::End, Some(2));
    mon.observe_encoded_parts(t(base, 2_100), 2, FrameOutcome::Drawn, Some(0.1), Some(0.0), None, None);
    assert!(spans.is_accum_allocated());
    mon.set_host_span_table(HostSpanTable::empty());
    assert!(!spans.is_accum_allocated());
}

#[test]
fn nested_rune_stage_suspends_and_resumes_runtime_host_span_with_reentrant_observe() {
    let table = HostSpanTable::new(&["runtime.dispatch", "view.timeline"]).unwrap();
    let (s_rt, s_view) = (HostSpanId::new(0).unwrap(), HostSpanId::new(1).unwrap());

    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap().with_host_span_table(table);
    mon.set_visible(true);
    let spans = mon.host_spans();
    let base = rune::time::now();

    mon.observe_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(7));
    mon.observe_stage_parts(t(base, 0), FrameStage::Runtime, StageBoundary::Begin, Some(7));

    spans.record_host_span_at(s_rt, t(base, 100), t(base, 900), || {
        mon.observe_stage_parts(t(base, 200), FrameStage::View, StageBoundary::Begin, Some(7));
        spans.record_host_span_at(s_view, t(base, 250), t(base, 400), || {});
        mon.observe_stage_parts(t(base, 500), FrameStage::View, StageBoundary::End, Some(7));

        mon.observe_stage_parts(t(base, 500), FrameStage::Layout, StageBoundary::Begin, Some(7));
        mon.observe_stage_parts(t(base, 550), FrameStage::Text, StageBoundary::Begin, Some(7));
        mon.observe_stage_parts(t(base, 650), FrameStage::Text, StageBoundary::End, Some(7));
        mon.observe_stage_parts(t(base, 700), FrameStage::Layout, StageBoundary::End, Some(7));
    });

    mon.observe_stage_parts(t(base, 1_000), FrameStage::Runtime, StageBoundary::End, Some(7));
    mon.observe_stage_parts(t(base, 1_000), FrameStage::Redraw, StageBoundary::End, Some(7));
    mon.observe_encoded_parts(t(base, 1_000), 7, FrameOutcome::Drawn, Some(1.0), Some(0.0), None, None);

    let st = mon.snapshot(t(base, 1_000)).frames().next().unwrap().stages.unwrap();
    assert_eq!(st.get(FrameStage::Runtime), Duration::from_micros(500));
    assert_eq!(st.get(FrameStage::View), Duration::from_micros(300));
    assert_eq!(st.get(FrameStage::Layout), Duration::from_micros(100));
    assert_eq!(st.get(FrameStage::Text), Duration::from_micros(100));

    let HostAttribution::Available(sum) = mon.last_host_attribution().unwrap() else {
        panic!("expected Available");
    };
    assert_eq!(sum.runtime_attributed_us(), 300);
    assert_eq!(sum.stage_attributed_us[4], 150);
    assert_eq!(sum.stage_attributed_us[6], 0);
    assert_eq!(sum.stage_attributed_us[7], 0);
    assert_eq!(sum.entries().len(), 2);
    assert_eq!((sum.entries()[0].stage_idx, sum.entries()[0].span_id, sum.entries()[0].us), (3, 0, 300));
    assert_eq!((sum.entries()[1].stage_idx, sum.entries()[1].span_id, sum.entries()[1].us), (4, 1, 150));
    assert_eq!(500 - sum.runtime_attributed_us(), 200);
}

#[test]
fn poll_followups_raw_ns_top_system_empty_name_and_top_8_omitted_us() {
    static NAMES: [&str; 10] = ["s0", "s1", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9"];
    let table = HostSpanTable::new(&NAMES).unwrap();
    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap().with_host_span_table(table);
    mon.set_visible(true);
    let spans = mon.host_spans();
    let base = rune::time::now();

    mon.observe_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(0));
    mon.observe_stage_parts(t(base, 0), FrameStage::Runtime, StageBoundary::Begin, Some(0));

    let mut cur = 0u64;
    for dur in [100u64, 250] {
        spans.note_poll_pass();
        spans.record_host_span_at(HostSpanId::new(0).unwrap(), t(base, cur), t(base, cur + dur), || {});
        cur += dur;
    }
    for i in 1..10u8 {
        let dur = u64::from(i) * 20;
        spans.record_host_span_at(HostSpanId::new(i).unwrap(), t(base, cur), t(base, cur + dur), || {});
        cur += dur;
    }
    // Empty name ignored even if huge; raw-ns comparison distinguishes sub-µs durations.
    spans.record_system_sample("", Duration::from_millis(99));
    spans.record_system_sample("sys_1100ns", Duration::from_nanos(1_100));
    spans.record_system_sample("sys_1400ns", Duration::from_nanos(1_400));
    spans.record_system_sample("sys_1400ns_tie", Duration::from_nanos(1_400));

    mon.observe_stage_parts(t(base, cur), FrameStage::Runtime, StageBoundary::End, Some(0));
    mon.observe_stage_parts(t(base, cur), FrameStage::Redraw, StageBoundary::End, Some(0));
    mon.observe_encoded_parts(t(base, cur), 0, FrameOutcome::Drawn, Some(1.0), Some(0.2), None, None);

    let HostAttribution::Available(sum) = mon.last_host_attribution().unwrap() else {
        panic!("expected Available");
    };
    assert_eq!(sum.poll_count, 2);
    assert_eq!(sum.top_system, Some("sys_1400ns"));
    assert_eq!(sum.top_system_us, 1);
    assert_eq!(sum.entries().len(), EXPORT_TOP_SPANS);
    assert_eq!((sum.entries()[0].span_id, sum.entries()[0].us), (0, 350));
    assert_eq!((sum.entries()[7].span_id, sum.entries()[7].us), (3, 60));
    assert_eq!(sum.omitted_us, 60);
    assert_eq!(sum.runtime_attributed_us(), 1_250);
}

#[test]
fn invalid_host_spans_token_guards_backward_timestamps_and_non_consuming_mismatch() {
    let table = HostSpanTable::new(&["a", "b"]).unwrap();
    let (s_a, s_b, s_unknown) = (
        HostSpanId::new(0).unwrap(),
        HostSpanId::new(1).unwrap(),
        HostSpanId::new(5).unwrap(),
    );

    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap().with_host_span_table(table);
    mon.set_visible(true);
    let spans = mon.host_spans();
    let base = rune::time::now();

    // 1. Unknown HostSpanId invalidates ONLY host attribution; stages and work stay valid.
    mon.observe_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(1));
    mon.observe_stage_parts(t(base, 100), FrameStage::Runtime, StageBoundary::Begin, Some(1));
    spans.record_host_span_at(s_unknown, t(base, 150), t(base, 250), || {});
    mon.observe_stage_parts(t(base, 400), FrameStage::Runtime, StageBoundary::End, Some(1));
    mon.observe_stage_parts(t(base, 500), FrameStage::Redraw, StageBoundary::End, Some(1));
    mon.observe_encoded_parts(t(base, 500), 1, FrameOutcome::Drawn, Some(0.5), Some(0.1), None, None);
    assert_eq!(mon.last_host_attribution(), Some(HostAttribution::Unavailable(HostSpanInvalidReason::UnknownSpan)));
    let f1 = mon.snapshot(t(base, 500)).frames().last().unwrap();
    assert_eq!(f1.work, Some(Duration::from_micros(600)));
    assert_eq!(f1.stages.unwrap().get(FrameStage::Runtime), Duration::from_micros(300));

    // 2. Stack depth overflow (> MAX_SPAN_DEPTH).
    mon.observe_stage_parts(t(base, 1_000), FrameStage::Redraw, StageBoundary::Begin, Some(2));
    for d in 0..=MAX_SPAN_DEPTH {
        let _ = spans.enter_span_at(s_a, t(base, 1_000 + d as u64 * 10));
    }
    mon.observe_stage_parts(t(base, 1_500), FrameStage::Redraw, StageBoundary::End, Some(2));
    mon.observe_encoded_parts(t(base, 1_500), 2, FrameOutcome::Drawn, Some(0.4), Some(0.1), None, None);
    assert_eq!(mon.last_host_attribution(), Some(HostAttribution::Unavailable(HostSpanInvalidReason::SpanDepthOverflow)));
    assert!(mon.snapshot(t(base, 1_500)).frames().last().unwrap().stages.is_some());

    // 3. Out-of-order manual exit & token replay at same depth.
    mon.observe_stage_parts(t(base, 2_000), FrameStage::Redraw, StageBoundary::Begin, Some(3));
    let tok1 = spans.enter_span_at(s_a, t(base, 2_050)).unwrap();
    let replay = tok1.duplicate_for_test();
    spans.exit_span_at(tok1, t(base, 2_100));
    let _tok2 = spans.enter_span_at(s_b, t(base, 2_150)).unwrap(); // same depth 0, new entry_id!
    spans.exit_span_at(replay, t(base, 2_200)); // must NOT pop _tok2; invalidates as UnbalancedSpan
    mon.observe_stage_parts(t(base, 2_300), FrameStage::Redraw, StageBoundary::End, Some(3));
    mon.observe_encoded_parts(t(base, 2_300), 3, FrameOutcome::Drawn, Some(0.3), Some(0.1), None, None);
    assert_eq!(mon.last_host_attribution(), Some(HostAttribution::Unavailable(HostSpanInvalidReason::UnbalancedSpan)));

    // 4. Cross-window token cannot pop another window's active span.
    let mut other_mon = WindowMonitor::new(MonitorConfig::default()).unwrap().with_host_span_table(table);
    other_mon.set_visible(true);
    let other_spans = other_mon.host_spans();
    other_mon.observe_stage_parts(t(base, 3_000), FrameStage::Redraw, StageBoundary::Begin, Some(4));
    let foreign_tok = other_spans.enter_span_at(s_a, t(base, 3_010)).unwrap();

    mon.observe_stage_parts(t(base, 3_000), FrameStage::Redraw, StageBoundary::Begin, Some(4));
    let own_tok = spans.enter_span_at(s_a, t(base, 3_020)).unwrap();
    spans.exit_span_at(foreign_tok, t(base, 3_050)); // ignored (wrong monitor_id)
    spans.exit_span_at(own_tok, t(base, 3_120));
    mon.observe_stage_parts(t(base, 3_200), FrameStage::Redraw, StageBoundary::End, Some(4));
    mon.observe_encoded_parts(t(base, 3_200), 4, FrameOutcome::Drawn, Some(0.2), Some(0.0), None, None);
    let HostAttribution::Available(sum) = mon.last_host_attribution().unwrap() else {
        panic!("foreign token must not disrupt this window's span");
    };
    assert_eq!(sum.entries()[0].us, 100);

    // 5. Stage-crossing exit rejected (UnbalancedSpan).
    mon.observe_stage_parts(t(base, 4_000), FrameStage::Redraw, StageBoundary::Begin, Some(5));
    mon.observe_stage_parts(t(base, 4_010), FrameStage::Runtime, StageBoundary::Begin, Some(5));
    let cross_tok = spans.enter_span_at(s_a, t(base, 4_020)).unwrap();
    mon.observe_stage_parts(t(base, 4_050), FrameStage::View, StageBoundary::Begin, Some(5));
    spans.exit_span_at(cross_tok, t(base, 4_080)); // opened in Runtime, exited inside View!
    mon.observe_stage_parts(t(base, 4_100), FrameStage::View, StageBoundary::End, Some(5));
    mon.observe_stage_parts(t(base, 4_150), FrameStage::Runtime, StageBoundary::End, Some(5));
    mon.observe_stage_parts(t(base, 4_200), FrameStage::Redraw, StageBoundary::End, Some(5));
    mon.observe_encoded_parts(t(base, 4_200), 5, FrameOutcome::Drawn, Some(0.2), Some(0.0), None, None);
    assert_eq!(mon.last_host_attribution(), Some(HostAttribution::Unavailable(HostSpanInvalidReason::UnbalancedSpan)));

    // 6. Backward timestamps on SpanEnter and SpanExit -> NonMonotonicTimestamp (equal stays valid).
    mon.observe_stage_parts(t(base, 5_000), FrameStage::Redraw, StageBoundary::Begin, Some(6));
    let eq_tok = spans.enter_span_at(s_a, t(base, 5_000)).unwrap();
    spans.exit_span_at(eq_tok, t(base, 5_000)); // equal timestamp valid
    let _ = spans.enter_span_at(s_a, t(base, 4_999)); // backwards enter!
    mon.observe_stage_parts(t(base, 5_100), FrameStage::Redraw, StageBoundary::End, Some(6));
    mon.observe_encoded_parts(t(base, 5_100), 6, FrameOutcome::Drawn, Some(0.1), Some(0.0), None, None);
    assert_eq!(mon.last_host_attribution(), Some(HostAttribution::Unavailable(HostSpanInvalidReason::NonMonotonicTimestamp)));

    mon.observe_stage_parts(t(base, 5_200), FrameStage::Redraw, StageBoundary::Begin, Some(7));
    let bw_tok = spans.enter_span_at(s_a, t(base, 5_250)).unwrap();
    spans.exit_span_at(bw_tok, t(base, 5_240)); // backwards exit!
    mon.observe_stage_parts(t(base, 5_300), FrameStage::Redraw, StageBoundary::End, Some(7));
    mon.observe_encoded_parts(t(base, 5_300), 7, FrameOutcome::Drawn, Some(0.1), Some(0.0), None, None);
    assert_eq!(mon.last_host_attribution(), Some(HostAttribution::Unavailable(HostSpanInvalidReason::NonMonotonicTimestamp)));

    // 7. Interrupted.
    mon.observe_stage_parts(t(base, 6_000), FrameStage::Redraw, StageBoundary::Begin, Some(8));
    mon.observe(FrameObservation::Interrupted);
    mon.observe_stage_parts(t(base, 6_100), FrameStage::Redraw, StageBoundary::End, Some(8));
    mon.observe_encoded_parts(t(base, 6_100), 8, FrameOutcome::Drawn, Some(0.1), Some(0.0), None, None);
    assert_eq!(mon.last_host_attribution(), Some(HostAttribution::Unavailable(HostSpanInvalidReason::Interrupted)));

    // 8. Mismatched Encoded does NOT consume rightful attempt's stages or host spans!
    mon.observe_stage_parts(t(base, 7_000), FrameStage::Redraw, StageBoundary::Begin, Some(9));
    spans.record_host_span_at(s_a, t(base, 7_020), t(base, 7_120), || {});
    mon.observe_stage_parts(t(base, 7_200), FrameStage::Redraw, StageBoundary::End, Some(9));
    mon.observe_encoded_parts(t(base, 7_200), 999, FrameOutcome::Drawn, Some(0.2), Some(0.0), None, None);
    assert_eq!(mon.last_host_attribution(), Some(HostAttribution::Unavailable(HostSpanInvalidReason::SequenceMismatch)));
    assert!(mon.snapshot(t(base, 7_200)).frames().last().unwrap().stages.is_none());
    // Now rightful Encoded(9) arrives and retrieves BOTH stages and host spans!
    mon.observe_encoded_parts(t(base, 7_200), 9, FrameOutcome::Drawn, Some(0.2), Some(0.0), None, None);
    assert!(mon.snapshot(t(base, 7_200)).frames().last().unwrap().stages.is_some());
    let HostAttribution::Available(sum) = mon.last_host_attribution().unwrap() else {
        panic!("rightful Encoded(9) must still retrieve host spans after mismatched Encoded(999)");
    };
    assert_eq!(sum.entries()[0].us, 100);

    // 9. Repeated seq (e.g. web Unchanged closed without Encoded) resets cleanly, and panic unwind pops.
    mon.observe_stage_parts(t(base, 8_000), FrameStage::Redraw, StageBoundary::Begin, Some(10));
    spans.record_host_span_at(s_a, t(base, 8_050), t(base, 8_450), || {});
    mon.observe_stage_parts(t(base, 8_500), FrameStage::Redraw, StageBoundary::End, Some(10));
    mon.observe_stage_parts(t(base, 9_000), FrameStage::Redraw, StageBoundary::Begin, Some(10));
    let panicked = catch_unwind(AssertUnwindSafe(|| {
        spans.record_host_span_at(s_b, t(base, 9_100), t(base, 9_250), || panic!("unwind"));
    }));
    assert!(panicked.is_err());
    mon.observe_stage_parts(t(base, 9_300), FrameStage::Redraw, StageBoundary::End, Some(10));
    mon.observe_encoded_parts(t(base, 9_300), 10, FrameOutcome::Drawn, Some(0.3), Some(0.0), None, None);
    let HostAttribution::Available(sum) = mon.last_host_attribution().unwrap() else {
        panic!("repeated seq + panic unwind should recover cleanly");
    };
    assert_eq!((sum.entries()[0].span_id, sum.entries()[0].us), (1, 150));

    // 10. Exact nanosecond runtime residual: 1400 ns runtime - 600 ns attributed = 800 ns -> 1 us.
    mon.set_export_recording(true);
    let b2 = t(base, 10_000);
    mon.observe_stage_parts(tn(b2, 0), FrameStage::Redraw, StageBoundary::Begin, Some(11));
    mon.observe_stage_parts(tn(b2, 0), FrameStage::Runtime, StageBoundary::Begin, Some(11));
    spans.record_host_span_at(s_a, tn(b2, 100), tn(b2, 700), || {});
    mon.observe_stage_parts(tn(b2, 1_400), FrameStage::Runtime, StageBoundary::End, Some(11));
    mon.observe_stage_parts(tn(b2, 1_400), FrameStage::Redraw, StageBoundary::End, Some(11));
    mon.observe_encoded_parts(tn(b2, 1_400), 11, FrameOutcome::Drawn, Some(6.0), Some(0.0), None, None);
    let raw = mon.capture_export_at(tn(b2, 1_400), ExportMeta::default(), None, "off").to_json_string();
    assert!(raw.contains("\"uninstrumentedRuntimeMs\": 0.001"), "raw={raw}");
    let root = JsonParser::parse(&raw).expect("valid export JSON");
    let frames = root.get("frames");
    let cols: Vec<&str> = frames.get("cols").as_arr().iter().map(Json::as_str).collect();
    assert_eq!(
        cols[12..=15],
        ["omittedHostUs", "rtUninstrUs", "topSys", "topSysUs"],
        "unexpected frame columns: {cols:?}"
    );
    let rows = frames.get("rows").as_arr();
    assert_eq!(rows.len(), 1, "expected 1 exported frame row: {raw}");
    let row = rows[0].as_arr();
    assert_eq!(row[12].as_f64(), 0.0, "expected omittedHostUs=0 in frame row: {raw}");
    assert_eq!(row[13].as_f64(), 1.0, "expected rtUninstrUs=1 in frame row: {raw}");
    assert_eq!(row[14], Json::Null, "expected topSys=null in frame row: {raw}");
    assert_eq!(row[15], Json::Null, "expected topSysUs=null in frame row: {raw}");
}

#[test]
fn gate_disabled_and_monitor_drop_detach_perform_zero_clock_reads() {
    let table = HostSpanTable::new(&["work"]).unwrap();
    let id = HostSpanId::new(0).unwrap();
    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap().with_host_span_table(table);
    let spans = mon.host_spans();
    let base = rune::time::now();
    let clock_calls = Cell::new(0usize);
    let ran = Cell::new(0usize);
    let clock = || {
        clock_calls.set(clock_calls.get() + 1);
        t(base, clock_calls.get() as u64 * 100)
    };

    let v = spans.record_host_span_with_clock(id, clock, || { ran.set(ran.get() + 1); 123 });
    assert_eq!((v, ran.get(), clock_calls.get()), (123, 1, 0));

    mon.set_visible(true);
    let _ = spans.record_host_span_with_clock(id, clock, || 456);
    assert_eq!(clock_calls.get(), 0);

    // Gate turned OFF mid-closure: drop reads ZERO times.
    mon.observe_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(1));
    spans.record_host_span_with_clock(id, clock, || {
        assert_eq!(clock_calls.get(), 1);
        mon.set_visible(false);
    });
    assert_eq!(clock_calls.get(), 1);

    // Drop monitor while Collecting with gate still enabled -> detached, ZERO clock reads!
    mon.set_visible(true);
    mon.observe_stage_parts(t(base, 500), FrameStage::Redraw, StageBoundary::Begin, Some(2));
    drop(mon);
    let after = spans.record_host_span_with_clock(id, clock, || 789);
    assert_eq!(after, 789);
    assert_eq!(clock_calls.get(), 1, "detached handle must not read clock after monitor drop");
}

#[test]
fn nested_runtime_sub_stages_do_not_double_count_and_reduce_rt_uninstr_us() {
    let table = HostSpanTable::new(&["poll.runtime"]).unwrap();
    let s_poll = HostSpanId::new(0).unwrap();

    let mut mon = WindowMonitor::new(MonitorConfig::default())
        .unwrap()
        .with_host_span_table(table);
    mon.set_visible(true);
    mon.set_export_recording(true);
    let spans = mon.host_spans();
    let base = rune::time::now();

    // Frame 1: 1000 us Runtime with 200 us host poll span and 700 us unattributed runtime work
    // -> exclusive Runtime = 1000 us, rtUninstrUs = 800 us.
    mon.observe_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(1));
    mon.observe_stage_parts(t(base, 0), FrameStage::Runtime, StageBoundary::Begin, Some(1));
    spans.record_host_span_at(s_poll, t(base, 100), t(base, 300), || {});
    mon.observe_stage_parts(t(base, 1_000), FrameStage::Runtime, StageBoundary::End, Some(1));
    mon.observe_stage_parts(t(base, 1_000), FrameStage::Redraw, StageBoundary::End, Some(1));
    mon.observe_encoded_parts(t(base, 1_000), 1, FrameOutcome::Drawn, Some(1.0), Some(0.0), None, None);

    // Frame 2: same 1000 us Runtime, now bracketing nested Input (with inner Input),
    // Commit (with inner Commit + View), Layout (with inner Layout), Motion, and Paint
    // (with inner Paint), leaving only 100 us uninstrumented Runtime around the 200 us host poll.
    let f2 = t(base, 2_000);
    mon.observe_stage_parts(t(f2, 0), FrameStage::Redraw, StageBoundary::Begin, Some(2));
    mon.observe_stage_parts(t(f2, 0), FrameStage::Runtime, StageBoundary::Begin, Some(2));
    // 0..50: uninstrumented Runtime (50 us)
    // 50..250: host poll span inside Runtime (200 us attributed to Runtime)
    spans.record_host_span_at(s_poll, t(f2, 50), t(f2, 250), || {});
    // 250..400: Input with nested Input (total 150 us, zero double-count)
    mon.observe_stage_parts(t(f2, 250), FrameStage::Input, StageBoundary::Begin, Some(2));
    mon.observe_stage_parts(t(f2, 280), FrameStage::Input, StageBoundary::Begin, Some(2));
    mon.observe_stage_parts(t(f2, 360), FrameStage::Input, StageBoundary::End, Some(2));
    mon.observe_stage_parts(t(f2, 400), FrameStage::Input, StageBoundary::End, Some(2));
    // 400..650: Commit with nested Commit + View (Commit excl = 150 us, View = 100 us)
    mon.observe_stage_parts(t(f2, 400), FrameStage::Commit, StageBoundary::Begin, Some(2));
    mon.observe_stage_parts(t(f2, 430), FrameStage::Commit, StageBoundary::Begin, Some(2));
    mon.observe_stage_parts(t(f2, 450), FrameStage::View, StageBoundary::Begin, Some(2));
    mon.observe_stage_parts(t(f2, 550), FrameStage::View, StageBoundary::End, Some(2));
    mon.observe_stage_parts(t(f2, 600), FrameStage::Commit, StageBoundary::End, Some(2));
    mon.observe_stage_parts(t(f2, 650), FrameStage::Commit, StageBoundary::End, Some(2));
    // 650..750: Layout with nested Layout (total 100 us, zero double-count)
    mon.observe_stage_parts(t(f2, 650), FrameStage::Layout, StageBoundary::Begin, Some(2));
    mon.observe_stage_parts(t(f2, 670), FrameStage::Layout, StageBoundary::Begin, Some(2));
    mon.observe_stage_parts(t(f2, 720), FrameStage::Layout, StageBoundary::End, Some(2));
    mon.observe_stage_parts(t(f2, 750), FrameStage::Layout, StageBoundary::End, Some(2));
    // 750..950: Motion containing nested Paint with inner Paint (Motion excl = 80 us, Paint = 120 us)
    mon.observe_stage_parts(t(f2, 750), FrameStage::Motion, StageBoundary::Begin, Some(2));
    mon.observe_stage_parts(t(f2, 800), FrameStage::Paint, StageBoundary::Begin, Some(2));
    mon.observe_stage_parts(t(f2, 820), FrameStage::Paint, StageBoundary::Begin, Some(2));
    mon.observe_stage_parts(t(f2, 900), FrameStage::Paint, StageBoundary::End, Some(2));
    mon.observe_stage_parts(t(f2, 920), FrameStage::Paint, StageBoundary::End, Some(2));
    mon.observe_stage_parts(t(f2, 950), FrameStage::Motion, StageBoundary::End, Some(2));
    // 950..1000: uninstrumented Runtime (50 us)
    mon.observe_stage_parts(t(f2, 1_000), FrameStage::Runtime, StageBoundary::End, Some(2));
    mon.observe_stage_parts(t(f2, 1_000), FrameStage::Redraw, StageBoundary::End, Some(2));
    mon.observe_encoded_parts(t(f2, 1_000), 2, FrameOutcome::Drawn, Some(1.0), Some(0.0), None, None);

    let snap = mon.snapshot(t(f2, 1_000));
    let frames: Vec<_> = snap.frames().collect();
    assert_eq!(frames.len(), 2);

    let st1 = frames[0].stages.unwrap();
    assert_eq!(st1.get(FrameStage::Runtime), Duration::from_micros(1_000));

    let st2 = frames[1].stages.unwrap();
    assert_eq!(st2.get(FrameStage::Runtime), Duration::from_micros(300));
    assert_eq!(st2.get(FrameStage::Input), Duration::from_micros(150));
    assert_eq!(st2.get(FrameStage::Commit), Duration::from_micros(150));
    assert_eq!(st2.get(FrameStage::View), Duration::from_micros(100));
    assert_eq!(st2.get(FrameStage::Layout), Duration::from_micros(100));
    assert_eq!(st2.get(FrameStage::Motion), Duration::from_micros(80));
    assert_eq!(st2.get(FrameStage::Paint), Duration::from_micros(120));
    // Exact conservation: sum of all exclusive stages equals the 1000 us Redraw window (no double-count).
    assert_eq!(st2.total_exclusive_nanos(), 1_000_000);

    let export = mon.capture_export_at(t(f2, 1_000), ExportMeta::default(), None, "off");
    assert_eq!(export.frames.len(), 2);
    assert_eq!(export.frames[0].runtime_uninstrumented_us(), 800);
    assert_eq!(export.frames[1].runtime_uninstrumented_us(), 100);
}

#[test]
fn backfill_guards_last_host_attribution_inserts_missing_slot_and_preserves_zero_us_top_system() {
    let table = HostSpanTable::new(&["view", "a11y"]).unwrap();
    let s_view = HostSpanId::new(0).unwrap();
    let mut mon = WindowMonitor::new(MonitorConfig::default())
        .unwrap()
        .with_host_span_table(table);
    mon.set_visible(true);
    let spans = mon.host_spans();
    let base = rune::time::now();

    // Drawn seq 1 with a view span.
    mon.observe_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(1));
    mon.observe_stage_parts(t(base, 10), FrameStage::Runtime, StageBoundary::Begin, Some(1));
    spans.record_host_span_at(s_view, t(base, 20), t(base, 220), || {});
    mon.observe_stage_parts(t(base, 250), FrameStage::Runtime, StageBoundary::End, Some(1));
    mon.observe_stage_parts(t(base, 300), FrameStage::Redraw, StageBoundary::End, Some(1));
    mon.observe_encoded_parts(t(base, 350), 1, FrameOutcome::Drawn, Some(2.0), Some(0.5), None, None);

    // While last_attempt is Drawn(1), backfill updates both last_host_attribution and drawn attribution.
    let mut early = HostSpanSummary::default();
    early.poll_count = 1;
    mon.record_post_frame_a11y_spans(Some(1), early);
    let Some(HostAttribution::Available(after_early)) = mon.last_host_attribution() else {
        panic!("expected Available last_host_attribution for drawn seq 1");
    };
    assert_eq!(after_early.poll_count, 1);

    // Subsequent Unchanged seq 2 replaces last_host_attribution; late backfill for seq 1 must not mutate it.
    mon.observe_stage_parts(t(base, 400), FrameStage::Redraw, StageBoundary::Begin, Some(2));
    mon.observe_stage_parts(t(base, 410), FrameStage::Runtime, StageBoundary::Begin, Some(2));
    spans.record_host_span_at(s_view, t(base, 420), t(base, 470), || {});
    mon.observe_stage_parts(t(base, 480), FrameStage::Runtime, StageBoundary::End, Some(2));
    mon.observe_stage_parts(t(base, 500), FrameStage::Redraw, StageBoundary::End, Some(2));
    mon.observe_encoded_parts(t(base, 550), 2, FrameOutcome::Unchanged, None, None, None, None);
    let last_before = mon.last_host_attribution();
    assert!(matches!(last_before, Some(HostAttribution::Available(_))));

    let a11y_idx = crate::stages::stage_index(FrameStage::A11y).unwrap() as u8;
    let mut late = HostSpanSummary::default();
    late.entries[0] = HostSpanEntry { stage_idx: a11y_idx, span_id: 1, us: 400 };
    late.len = 1;
    mon.record_post_frame_a11y_spans(Some(1), late);
    assert_eq!(mon.last_host_attribution(), last_before);
    let Some(HostAttribution::Available(drawn)) = mon.last_drawn_host_attribution() else {
        panic!("expected Available last_drawn_host_attribution");
    };
    assert!(drawn.entries().iter().any(|e| e.stage_idx == a11y_idx && e.span_id == 1 && e.us == 400));

    // Empty table with unavailable attribution omits frame_host_spans on encode; backfill inserts and syncs gauge.
    let mut empty_mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    empty_mon.set_visible(true);
    // Keep seq 1 as held_peak so host_spans_for_seq(2) reads frame_host_spans directly.
    empty_mon.observe_encoded_parts(t(base, 1_000), 1, FrameOutcome::Drawn, Some(10.0), Some(0.0), None, None);
    empty_mon.observe_encoded_parts(t(base, 2_000), 2, FrameOutcome::Drawn, Some(1.0), Some(0.0), None, None);
    assert_eq!(empty_mon.host_spans_for_seq(2), None);
    let before_bytes = empty_mon.retained_bytes();
    let mut zero_sys = HostSpanSummary::default();
    zero_sys.poll_count = 3;
    zero_sys.top_system = Some("fast_sys");
    zero_sys.top_system_us = 0;
    empty_mon.record_post_frame_a11y_spans(Some(2), zero_sys);
    assert_eq!(empty_mon.host_spans_for_seq(2), Some(zero_sys));
    assert!(empty_mon.retained_bytes() > before_bytes);
    if procwatch::gauges_enabled() {
        assert_eq!(empty_mon.cached_gauge_bytes(), empty_mon.retained_bytes());
    }
    let mut more_polls = HostSpanSummary::default();
    more_polls.poll_count = 2;
    empty_mon.record_post_frame_a11y_spans(Some(2), more_polls);
    assert_eq!(empty_mon.host_spans_for_seq(2).unwrap().poll_count, 5);

    // merge_summaries accepts a 0-us top_system when base has None, keeps winner on ties, replaces when slower.
    let merged = crate::spans::merge_summaries(HostSpanSummary::default(), zero_sys);
    assert_eq!(merged.top_system, Some("fast_sys"));
    assert_eq!(merged.top_system_us, 0);
    let mut tie_sys = HostSpanSummary::default();
    tie_sys.top_system = Some("tie_sys");
    assert_eq!(crate::spans::merge_summaries(merged, tie_sys).top_system, Some("fast_sys"));
    let mut slow_sys = HostSpanSummary::default();
    slow_sys.top_system = Some("slow_sys");
    slow_sys.top_system_us = 5;
    let merged_slow = crate::spans::merge_summaries(merged, slow_sys);
    assert_eq!((merged_slow.top_system, merged_slow.top_system_us), (Some("slow_sys"), 5));

    // ExportFrame::from_parts clamps host_span_len and merge_host_spans accepts 0-us top_system when idx == 0.
    let mut frame = ExportFrame::from_parts(crate::export_ring::ExportFrameParts {
        seq: 9,
        at_us: 100,
        outcome: FrameOutcome::Drawn,
        work_us: Some(500),
        pacing_us: 0,
        input_to_frame_us: None,
        poll_count: 0,
        flags: EXPORT_FLAG_STAGE_VALID | EXPORT_FLAG_HOST_VALID,
        ui_alloc_bytes: 0,
        ui_alloc_count: 0,
        ui_net_alloc_bytes: 0,
        stages_us: [0; EXPORT_STAGE_COUNT],
        host_spans: [HostSpanEntry::default(); EXPORT_TOP_SPANS],
        host_span_len: 200,
        omitted_host_us: 0,
        runtime_uninstrumented_us: 0,
        top_system_idx: 0,
        top_system_us: 0,
        gpu_us: None,
        draw_calls: 0,
        render_passes: 0,
        damage_pct: None,
        exec_path: FrameExecPath::Unknown,
        whole_why_idx: 0,
        paint_passes: 0,
        pacing_code: FramePacingCode::Unknown,
        present_wait_us: None,
        present_dt_us: None,
        target_lag_us: None,
    });
    assert_eq!(frame.host_span_len, EXPORT_TOP_SPANS as u8);
    assert_eq!(frame.host_spans_iter().len(), EXPORT_TOP_SPANS);
    let mut top_systems = Vec::new();
    frame.merge_host_spans(zero_sys, &mut top_systems);
    assert_eq!(frame.top_system_idx(), 1);
    assert_eq!(frame.top_system_from(&top_systems), Some("fast_sys"));
    assert_eq!(frame.top_system_us(), 0);
    frame.merge_host_spans(tie_sys, &mut top_systems);
    assert_eq!(frame.top_system_from(&top_systems), Some("fast_sys"));
    frame.merge_host_spans(slow_sys, &mut top_systems);
    assert_eq!((frame.top_system_from(&top_systems), frame.top_system_us()), (Some("slow_sys"), 5));
}
