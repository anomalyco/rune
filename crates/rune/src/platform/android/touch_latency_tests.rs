//! Host-side tests for Android touch-event-to-presentation latency telemetry:
//! `DisplayTimingTracker` touch correlation & post-idle skew handling, `AndroidGpuTelemetry`
//! swapchain-change/drop discard flushing & `FrameGate` epoch filtering, deterministic
//! `TouchEncoded` / `Encoded` / `TouchPresented` delivery order, and `RuneView.kt` JNI parity.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use rune_gpu::PastPresentationTiming;

use crate::frame::encoded::FrameReports;
use crate::frame::present_time::DisplayTimingTracker;
use crate::frame::present_time::display_timing::MAX_PENDING_PRESENTS;
use crate::frame::stage::{
    CompletedPresentTime, ObservationRegistration, ObservationSlot, PendingTouchPresent,
    ResolvedTouchPresent, TouchLatencyTracker, WindowObservability, new_host_observability,
};
use crate::platform::android::stack::PageStack;
use crate::platform::android::surface::telemetry::{
    AndroidGpuTelemetry, deliver_sync_touch_present, deliver_touch_skipped,
    deliver_touch_unchanged, latch_touch_latency, stage_touch_drawn,
};
use crate::platform::android::touch::DecodedAndroidTouch;
use crate::runtime::Waker;
use crate::{
    App, AppSpec, FrameGate, FrameObservation, FrameOutcome, FrameSkip, FrameStage, StageBoundary,
    TouchEncodedTiming, TouchPhase, TouchPresentStatus, TouchPresentTiming, WindowSpec, el,
};

fn noop_waker() -> Waker {
    Arc::new(|| {})
}

fn make_stack() -> PageStack {
    let mut stack = PageStack::new(noop_waker());
    stack.set_host_visible(true);
    stack.set_host_focused(true);
    stack
}

fn sample(id: u32, actual: u64) -> PastPresentationTiming {
    PastPresentationTiming {
        present_id: id,
        desired_present_time_ns: 0,
        actual_present_time_ns: actual,
        earliest_present_time_ns: actual,
        present_margin_ns: 0,
    }
}

fn pending(seq: u64, epoch: u64, count: u32, enc_ns: u64, ev_ns: u64) -> PendingTouchPresent {
    PendingTouchPresent {
        seq,
        gate_epoch: epoch,
        sample_count: count,
        encode_mono_ns: Some(enc_ns),
        earliest_event_mono_ns: Some(ev_ns),
        latest_event_mono_ns: Some(ev_ns + 500_000),
    }
}

#[test]
fn display_timing_touch_presented_discarded_unavailable_and_post_idle_harvest() {
    let now = crate::time::now();
    let t0_ns = 1_000_000_000_000u64;
    let mut tracker = DisplayTimingTracker::new();

    assert!(!tracker.attach_touch(0, pending(1, 0, 1, t0_ns, t0_ns - 1_000)));
    assert!(!tracker.attach_touch(42, pending(1, 0, 1, t0_ns, t0_ns - 1_000)));

    // 1. Post-idle > 60 s harvest: valid `actual` close to `submitted_ns` is accepted!
    let (id_idle, evicted) =
        tracker.alloc_and_record(1, Some(now + Duration::from_millis(8)), now, t0_ns);
    assert!(evicted.is_none());
    let p_idle = pending(1, 0, 2, t0_ns + 2_000_000, t0_ns - 1_500_000);
    assert!(tracker.attach_touch(id_idle, p_idle));
    let mut pts = Vec::new();
    let mut touches = Vec::new();
    let actual_idle = t0_ns + 10_000_000;
    tracker.ingest(
        &[sample(id_idle, actual_idle)],
        t0_ns + 120_000_000_000, // 120 s idle after submit
        |pt| pts.push(pt),
        |tp| touches.push(tp),
    );
    assert_eq!(
        pts,
        vec![CompletedPresentTime {
            seq: 1,
            present_dt_us: None,
            target_lag_us: Some(2_000)
        }]
    );
    assert_eq!(touches.len(), 1);
    assert_eq!(touches[0].gate_epoch, 0);
    assert_eq!(touches[0].timing.seq, 1);
    assert_eq!(touches[0].timing.status, TouchPresentStatus::Presented);
    assert_eq!(touches[0].timing.sample_count, 2);
    assert_eq!(
        touches[0].timing.encode_to_present,
        Some(Duration::from_millis(8))
    );
    assert_eq!(
        touches[0].timing.earliest_event_to_present,
        Some(Duration::from_micros(11_500))
    );
    assert_eq!(
        touches[0].timing.latest_event_to_present,
        Some(Duration::from_millis(11))
    );

    // 2. Unavailable on `actual == 0` and on > 60 s skew from `submitted_ns`.
    let (id_zero, _) = tracker.alloc_and_record(2, None, now, t0_ns);
    let (id_skew, _) = tracker.alloc_and_record(3, None, now, t0_ns);
    let (id_future, _) = tracker.alloc_and_record(4, None, now, t0_ns + 100_000_000_000);
    assert!(tracker.attach_touch(id_zero, pending(2, 0, 1, t0_ns, t0_ns - 1_000)));
    assert!(tracker.attach_touch(id_skew, pending(3, 0, 3, t0_ns, t0_ns - 1_000)));
    assert!(tracker.attach_touch(
        id_future,
        pending(4, 0, 1, t0_ns + 100_000_000_000, t0_ns + 99_999_000_000)
    ));
    pts.clear();
    touches.clear();
    tracker.ingest(
        &[
            sample(id_zero, 0),
            sample(id_skew, t0_ns + 61_000_000_000),
            sample(id_future, t0_ns + 100_001_000_000),
        ],
        t0_ns + 1_000_000, // `id_future` is > 60 s ahead of `now_ns`
        |pt| pts.push(pt),
        |tp| touches.push(tp),
    );
    assert!(pts.is_empty());
    assert_eq!(
        touches,
        vec![
            ResolvedTouchPresent {
                gate_epoch: 0,
                timing: TouchPresentTiming::unavailable(2, 1)
            },
            ResolvedTouchPresent {
                gate_epoch: 0,
                timing: TouchPresentTiming::unavailable(3, 3)
            },
            ResolvedTouchPresent {
                gate_epoch: 0,
                timing: TouchPresentTiming::unavailable(4, 1)
            },
        ]
    );

    // 3. 16-slot ring wrap evicts oldest pending touch-tracked entry as `Discarded`.
    for i in 0..MAX_PENDING_PRESENTS {
        let seq = 10 + i as u64;
        let (id, ev) = tracker.alloc_and_record(seq, None, now, t0_ns + (i as u64) * 8_000_000);
        assert!(ev.is_none());
        if i == 0 || i == 1 || i == 15 {
            assert!(
                tracker.attach_touch(id, pending(seq, 7, (i + 1) as u32, t0_ns, t0_ns - 1_000))
            );
        }
    }
    let (_id17, ev17) = tracker.alloc_and_record(26, None, now, t0_ns + 200_000_000);
    assert_eq!(
        ev17,
        Some(ResolvedTouchPresent {
            gate_epoch: 7,
            timing: TouchPresentTiming::discarded(10, 1)
        })
    );

    // 4. `drain_discarded_and_clear` emits remaining entries in oldest-to-newest order across wrap.
    let mut drained = Vec::new();
    tracker.drain_discarded_and_clear(|item| drained.push((item.gate_epoch, item.timing)));
    assert_eq!(
        drained,
        vec![
            (7, TouchPresentTiming::discarded(11, 2)),
            (7, TouchPresentTiming::discarded(25, 16)),
        ]
    );
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ObsLog {
    RedrawEnd(Option<u64>),
    TouchEncoded(TouchEncodedTiming),
    Encoded(u64, FrameOutcome, Option<FrameSkip>),
    TouchPresented(TouchPresentTiming),
}

fn make_reports(
    gate: &FrameGate,
) -> (
    crate::frame::stage::HostObservability,
    FrameReports,
    Rc<RefCell<Vec<ObsLog>>>,
) {
    let log = Rc::new(RefCell::new(Vec::<ObsLog>::new()));
    let sink = Rc::clone(&log);
    let obs = new_host_observability(
        WindowObservability {
            on_frame_observation: Some(ObservationRegistration {
                gate: gate.clone(),
                hook: Box::new(move |ev| match ev {
                    FrameObservation::Stage(s)
                        if s.stage() == FrameStage::Redraw
                            && s.boundary() == StageBoundary::End =>
                    {
                        sink.borrow_mut().push(ObsLog::RedrawEnd(s.seq()));
                    }
                    FrameObservation::TouchEncoded(t) => {
                        sink.borrow_mut().push(ObsLog::TouchEncoded(*t))
                    }
                    FrameObservation::Encoded(e) => {
                        sink.borrow_mut()
                            .push(ObsLog::Encoded(e.seq(), e.outcome(), e.skipped()));
                    }
                    FrameObservation::TouchPresented(t) => {
                        sink.borrow_mut().push(ObsLog::TouchPresented(*t))
                    }
                    _ => {}
                }),
            }),
            ..Default::default()
        },
        Some("main"),
    );
    let slot: Option<ObservationSlot> = obs.observation_slot();
    let reports = FrameReports::with_observability(None, obs.wants_stages(), slot, Some("main"));
    (obs, reports, log)
}

#[test]
fn telemetry_swapchain_discard_epoch_filter_and_inline_order() {
    let gate = FrameGate::new(true);
    let epoch0 = gate.state().1;
    let (obs, mut reports, log) = make_reports(&gate);
    let mut telemetry = Some(Box::new(AndroidGpuTelemetry::new()));
    let mut touch_slot: Option<Box<TouchLatencyTracker>> = None;
    let now = crate::time::now();
    let t0_ns = 9_000_000_000u64;

    // Frame 0: armed & attached on swapchain gen 1; frame 1 switches to gen 2 -> frame 0 discarded.
    let id0 = telemetry
        .as_deref_mut()
        .unwrap()
        .record_present_submitted(1, 0, None, now, t0_ns);
    assert!(
        telemetry
            .as_deref_mut()
            .unwrap()
            .attach_touch(id0, pending(0, epoch0, 2, t0_ns + 1_000, t0_ns - 500))
    );
    let id1 = telemetry.as_deref_mut().unwrap().record_present_submitted(
        2,
        1,
        None,
        now,
        t0_ns + 8_000_000,
    );
    assert!(telemetry.as_deref_mut().unwrap().attach_touch(
        id1,
        pending(1, epoch0, 1, t0_ns + 9_000_000, t0_ns + 7_000_000)
    ));
    // Inline resolution for frame 1 during frame 1's settle.
    telemetry
        .as_deref_mut()
        .unwrap()
        .ingest_display_timings(&[sample(id1, t0_ns + 12_000_000)], t0_ns + 12_000_000);

    let mut scope = obs.enter_frame(&mut reports);
    let saved = scope.saved_attempt();
    scope.end();
    // `deliver_post_frame` for current_seq = 1 emits prior frame 0 Discarded immediately and
    // defers frame 1's Presented so it can be emitted after `Encoded(1)`.
    let deferred = telemetry
        .as_deref_mut()
        .unwrap()
        .deliver_post_frame(&mut reports, 1, true);
    assert_eq!(
        deferred.map(|d| (d.seq, d.status)),
        Some((1, TouchPresentStatus::Presented))
    );
    assert_eq!(
        *log.borrow(),
        vec![
            ObsLog::RedrawEnd(Some(0)),
            ObsLog::TouchPresented(TouchPresentTiming::discarded(0, 2)),
        ]
    );
    deliver_sync_touch_present(&reports, deferred);
    assert_eq!(log.borrow().len(), 3);
    reports.end_attempt(saved);

    // Stage drawn without armed present_id -> synchronous Unavailable.
    log.borrow_mut().clear();
    let mut scope = obs.enter_frame(&mut reports);
    let saved = scope.saved_attempt();
    touch_slot
        .get_or_insert_with(|| Box::new(TouchLatencyTracker::new()))
        .on_touch(epoch0, (t0_ns - 1_000_000) as i64, now, t0_ns);
    latch_touch_latency(&mut touch_slot, &reports);
    let (enc, sync_pt) =
        stage_touch_drawn(&mut touch_slot, &mut telemetry, epoch0, 0, Some(now), None);
    scope.end();
    if let Some(ev) = enc.as_ref() {
        reports.deliver_touch_encoded(ev);
    }
    let _ = reports.drawn(Some(now), Some(now), now, 0.0);
    deliver_sync_touch_present(&reports, sync_pt);
    reports.end_attempt(saved);
    assert!(matches!(
        log.borrow().as_slice(),
        [
            ObsLog::RedrawEnd(Some(0)),
            ObsLog::TouchEncoded(te),
            ObsLog::Encoded(0, FrameOutcome::Drawn, None),
            ObsLog::TouchPresented(tp),
        ] if te.seq == 0 && te.sample_count == 1 && tp.seq == 0 && tp.status == TouchPresentStatus::Unavailable
    ));

    // Unchanged & Skipped emit TouchEncoded before Encoded with no TouchPresented.
    #[cfg(not(target_arch = "wasm32"))]
    {
        log.borrow_mut().clear();
        let mut scope = obs.enter_frame(&mut reports);
        let saved = scope.saved_attempt();
        touch_slot
            .as_deref_mut()
            .unwrap()
            .on_touch(epoch0, (t0_ns - 2_000) as i64, now, t0_ns);
        latch_touch_latency(&mut touch_slot, &reports);
        scope.end();
        deliver_touch_unchanged(&mut touch_slot, &reports);
        reports.unchanged(None);
        reports.end_attempt(saved);
        assert!(matches!(
            log.borrow().as_slice(),
            [
                ObsLog::RedrawEnd(Some(1)),
                ObsLog::TouchEncoded(te),
                ObsLog::Encoded(1, FrameOutcome::Unchanged, None),
            ] if te.outcome == FrameOutcome::Unchanged && te.earliest.dispatch_to_encode.is_none()
        ));

        log.borrow_mut().clear();
        let mut scope = obs.enter_frame(&mut reports);
        let saved = scope.saved_attempt();
        touch_slot
            .as_deref_mut()
            .unwrap()
            .on_touch(epoch0, (t0_ns - 3_000) as i64, now, t0_ns);
        scope.end();
        deliver_touch_skipped(&mut touch_slot, &reports, FrameSkip::Surface);
        reports.skipped(FrameSkip::Surface);
        reports.end_attempt(saved);
        assert!(matches!(
            log.borrow().as_slice(),
            [
                ObsLog::RedrawEnd(Some(2)),
                ObsLog::TouchEncoded(te),
                ObsLog::Encoded(2, FrameOutcome::Skipped, Some(FrameSkip::Surface)),
            ] if te.outcome == FrameOutcome::Skipped && te.skipped == Some(FrameSkip::Surface)
        ));
    }

    // Flush on renderer drop while same epoch is enabled delivers Discarded.
    log.borrow_mut().clear();
    let id_drop = telemetry
        .as_deref_mut()
        .unwrap()
        .record_present_submitted(2, 5, None, now, t0_ns);
    assert!(
        telemetry
            .as_deref_mut()
            .unwrap()
            .attach_touch(id_drop, pending(5, epoch0, 4, t0_ns, t0_ns - 1_000))
    );
    telemetry
        .as_deref_mut()
        .unwrap()
        .flush_discarded_touch_presents(&reports);
    assert_eq!(
        *log.borrow(),
        vec![ObsLog::TouchPresented(TouchPresentTiming::discarded(5, 4))]
    );

    // Epoch rotation (off -> on) drops stale pending touch-present instead of leaking it.
    log.borrow_mut().clear();
    let id_stale = telemetry
        .as_deref_mut()
        .unwrap()
        .record_present_submitted(2, 6, None, now, t0_ns);
    assert!(
        telemetry
            .as_deref_mut()
            .unwrap()
            .attach_touch(id_stale, pending(6, epoch0, 1, t0_ns, t0_ns - 1_000))
    );
    gate.set_enabled(false);
    gate.set_enabled(true);
    telemetry
        .as_deref_mut()
        .unwrap()
        .flush_discarded_touch_presents(&reports);
    assert!(log.borrow().is_empty());

    // Disabled gate clears tracker without emitting.
    gate.set_enabled(false);
    let mut scope = obs.enter_frame(&mut reports);
    let saved = scope.saved_attempt();
    touch_slot
        .as_deref_mut()
        .unwrap()
        .on_touch(gate.state().1, (t0_ns - 1_000) as i64, now, t0_ns);
    scope.end();
    deliver_touch_unchanged(&mut touch_slot, &reports);
    deliver_touch_skipped(&mut touch_slot, &reports, FrameSkip::Covered);
    reports.end_attempt(saved);
    assert!(touch_slot.as_deref().unwrap().is_idle());
    assert!(log.borrow().is_empty());
}

#[test]
fn page_stack_headless_touch_order_batching_gating_and_visibility_reset() {
    let gate = FrameGate::new(false);
    let log = Rc::new(RefCell::new(Vec::<ObsLog>::new()));
    let sink = Rc::clone(&log);
    let app = App::new(AppSpec::new("Touch", (360.0, 800.0), || (), |_, _| el()))
        .on_frame_observation_when(gate.clone(), move |ev| match ev {
            FrameObservation::Stage(s)
                if s.stage() == FrameStage::Redraw && s.boundary() == StageBoundary::End =>
            {
                sink.borrow_mut().push(ObsLog::RedrawEnd(s.seq()));
            }
            FrameObservation::TouchEncoded(t) => sink.borrow_mut().push(ObsLog::TouchEncoded(*t)),
            FrameObservation::Encoded(e) => {
                sink.borrow_mut()
                    .push(ObsLog::Encoded(e.seq(), e.outcome(), e.skipped()));
            }
            FrameObservation::TouchPresented(t) => {
                sink.borrow_mut().push(ObsLog::TouchPresented(*t))
            }
            _ => {}
        });

    let mut stack = make_stack();
    stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);
    let _ = stack.pump();

    let mk = |id, phase, time_ns| DecodedAndroidTouch {
        id,
        phase,
        x: 20.0,
        y: 30.0,
        time_secs: 0.0,
        time_ns,
        telemetry: crate::el::PointerTelemetry::touch(id, None),
    };

    // 1. Disabled gate: zero observations and stale touch must not leak once enabled.
    stack.touch_decoded(mk(1, TouchPhase::Started, -1));
    gate.set_enabled(true);
    stack.step_top_frame(1.0 / 60.0);
    assert!(matches!(
        log.borrow().as_slice(),
        [
            ObsLog::RedrawEnd(Some(0)),
            ObsLog::Encoded(0, FrameOutcome::Drawn, None)
        ]
    ));

    // 2. Enabled gate: batched 3 samples -> Redraw:End -> TouchEncoded(1) -> Encoded(1) -> TouchPresented(1, Unavailable).
    log.borrow_mut().clear();
    let now_ns = crate::platform::android::surface::telemetry::monotonic_now_ns();
    let has_clock = now_ns > 10_000_000;
    stack.touch_decoded(mk(
        1,
        TouchPhase::Started,
        now_ns.saturating_sub(4_000_000) as i64,
    ));
    stack.touch_decoded(mk(
        1,
        TouchPhase::Moved,
        now_ns.saturating_sub(2_000_000) as i64,
    ));
    stack.touch_decoded(mk(
        1,
        TouchPhase::Ended,
        now_ns.saturating_sub(1_000_000) as i64,
    ));
    stack.step_top_frame(1.0 / 60.0);
    assert!(matches!(
        log.borrow().as_slice(),
        [
            ObsLog::RedrawEnd(Some(1)),
            ObsLog::TouchEncoded(te),
            ObsLog::Encoded(1, FrameOutcome::Drawn, None),
            ObsLog::TouchPresented(tp),
        ] if te.seq == 1
            && te.sample_count == 3
            && te.outcome == FrameOutcome::Drawn
            && (!has_clock || te.earliest.event_to_dispatch >= Some(Duration::from_millis(4)))
            && (!has_clock || te.latest.event_to_dispatch >= Some(Duration::from_millis(1)))
            && tp.seq == 1
            && tp.sample_count == 3
            && tp.status == TouchPresentStatus::Unavailable
            && tp.encode_to_present.is_none()
    ));

    // 3. Subsequent idle frame without touch emits no TouchEncoded / TouchPresented.
    log.borrow_mut().clear();
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(log.borrow().len(), 2);

    // 4. Hiding the page clears unlatched touch so a later visible frame is not attributed.
    log.borrow_mut().clear();
    stack.touch_decoded(mk(2, TouchPhase::Started, -1));
    stack.set_host_visible(false);
    stack.set_host_visible(true);
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(log.borrow().len(), 2);

    // 5. Gate toggle off -> on between touch and frame drops stale touch.
    log.borrow_mut().clear();
    stack.touch_decoded(mk(3, TouchPhase::Started, -1));
    gate.set_enabled(false);
    gate.set_enabled(true);
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(log.borrow().len(), 2);
}

#[test]
fn rune_view_kotlin_and_jni_touch_signature_stay_in_sync() {
    let view_src = include_str!("../../../android/src/main/java/dev/rune/RuneView.kt");
    let jni_touch_src = include_str!("host/touch.rs");
    assert!(view_src.contains("private object Api34MotionEvent"));
    assert!(view_src.contains("event.getHistoricalEventTimeNanos(historyIndex)"));
    assert!(view_src.contains("event.eventTimeNanos"));
    assert!(view_src.contains("timeNs: Long,"));
    assert!(jni_touch_src.contains("c\"(IIIIIFFFFFFFJJ)V\""));
    assert!(jni_touch_src.contains("time_ns: jlong,"));
}
