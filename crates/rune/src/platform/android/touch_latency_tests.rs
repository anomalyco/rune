//! Host-side tests for Android touch-event-to-presentation latency telemetry:
//! `DisplayTimingTracker` owner-tagged touch correlation & post-idle skew handling,
//! `SharedDisplayTiming` cross-page isolation, swapchain-change/drop discard flushing, live
//! `FrameGate` epoch validation on synchronous and async `TouchPresented`, deterministic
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
    CompletedPresentTime, HostObservability, ObservationRegistration, ObservationSlot,
    PendingTouchPresent, ResolvedTouchPresent, TouchLatencyTracker, WindowObservability,
    new_host_observability,
};
use crate::platform::android::stack::PageStack;
use crate::platform::android::surface::telemetry::{
    AndroidGpuTelemetry, SharedDisplayTiming, deliver_sync_touch_present, deliver_touch_skipped,
    deliver_touch_unchanged, flush_shared_display_timing, latch_touch_latency,
    should_harvest_display_timings, stage_touch_drawn,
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

#[derive(Clone, Debug, PartialEq, Eq)]
enum ObsLog {
    RedrawEnd(Option<u64>),
    PresentedTime(CompletedPresentTime),
    TouchEncoded(TouchEncodedTiming),
    Encoded(u64, FrameOutcome, Option<FrameSkip>),
    TouchPresented(TouchPresentTiming),
}

fn make_reports(
    gate: &FrameGate,
    name: &str,
) -> (
    HostObservability,
    FrameReports,
    u64,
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
                    FrameObservation::PresentedTime(pt) => {
                        sink.borrow_mut().push(ObsLog::PresentedTime(pt));
                    }
                    FrameObservation::TouchEncoded(t) => {
                        sink.borrow_mut().push(ObsLog::TouchEncoded(*t));
                    }
                    FrameObservation::Encoded(e) => {
                        sink.borrow_mut()
                            .push(ObsLog::Encoded(e.seq(), e.outcome(), e.skipped()));
                    }
                    FrameObservation::TouchPresented(t) => {
                        sink.borrow_mut().push(ObsLog::TouchPresented(*t));
                    }
                    _ => {}
                }),
            }),
            ..Default::default()
        },
        Some(name),
    );
    let slot: Option<ObservationSlot> = obs.observation_slot();
    let owner_id = slot.as_ref().unwrap().observer_id();
    let reports = FrameReports::with_observability(None, obs.wants_stages(), slot, Some(name));
    (obs, reports, owner_id, log)
}

#[test]
fn display_timing_touch_presented_discarded_unavailable_and_post_idle_harvest() {
    let now = crate::time::now();
    let t0_ns = 1_000_000_000_000u64;
    let mut tracker = DisplayTimingTracker::new();

    assert!(!tracker.attach_touch(1, 0, pending(1, 0, 1, t0_ns, t0_ns - 1_000)));
    assert!(!tracker.attach_touch(1, 42, pending(1, 0, 1, t0_ns, t0_ns - 1_000)));

    // 1. Post-idle > 60 s harvest: valid `actual` close to `submitted_ns` is accepted.
    let (id_idle, evicted) =
        tracker.alloc_and_record(1, 0, 1, Some(now + Duration::from_millis(8)), now, t0_ns);
    assert!(evicted.is_none());
    // Wrong owner cannot attach touch metadata to owner 1's `present_id`.
    assert!(!tracker.attach_touch(2, id_idle, pending(1, 0, 1, t0_ns, t0_ns - 1_000)));
    let p_idle = pending(1, 0, 2, t0_ns + 2_000_000, t0_ns - 1_500_000);
    assert!(tracker.attach_touch(1, id_idle, p_idle));
    let mut pts = Vec::new();
    let mut touches = Vec::new();
    let actual_idle = t0_ns + 10_000_000;
    tracker.ingest(
        &[sample(id_idle, actual_idle)],
        t0_ns + 120_000_000_000,
        |owner, _ep, pt| pts.push((owner, pt)),
        |owner, tp| touches.push((owner, tp)),
    );
    assert_eq!(
        pts,
        vec![(
            1,
            CompletedPresentTime {
                seq: 1,
                present_dt_us: None,
                target_lag_us: Some(2_000)
            }
        )]
    );
    assert_eq!(touches.len(), 1);
    assert_eq!(touches[0].0, 1);
    assert_eq!(touches[0].1.timing.status, TouchPresentStatus::Presented);
    assert_eq!(
        touches[0].1.timing.encode_to_present,
        Some(Duration::from_millis(8))
    );
    assert_eq!(
        touches[0].1.timing.earliest_event_to_present,
        Some(Duration::from_micros(11_500))
    );
    assert_eq!(
        touches[0].1.timing.latest_event_to_present,
        Some(Duration::from_millis(11))
    );

    // 2. Unavailable on `actual == 0`, > 60 s skew from `submitted_ns`, and > 60 s ahead of `now_ns`.
    let (id_zero, _) = tracker.alloc_and_record(1, 0, 2, None, now, t0_ns);
    let (id_skew, _) = tracker.alloc_and_record(2, 0, 3, None, now, t0_ns);
    let (id_future, _) = tracker.alloc_and_record(1, 0, 4, None, now, t0_ns + 100_000_000_000);
    assert!(tracker.attach_touch(1, id_zero, pending(2, 0, 1, t0_ns, t0_ns - 1_000)));
    assert!(tracker.attach_touch(2, id_skew, pending(3, 5, 3, t0_ns, t0_ns - 1_000)));
    assert!(tracker.attach_touch(
        1,
        id_future,
        pending(4, 0, 1, t0_ns + 100_000_000_000, t0_ns + 99_999_000_000),
    ));
    pts.clear();
    touches.clear();
    tracker.ingest(
        &[
            sample(id_zero, 0),
            sample(id_skew, t0_ns + 61_000_000_000),
            sample(id_future, t0_ns + 100_001_000_000),
        ],
        t0_ns + 1_000_000,
        |o, _ep, pt| pts.push((o, pt)),
        |o, tp| touches.push((o, tp)),
    );
    assert!(pts.is_empty());
    assert_eq!(
        touches,
        vec![
            (
                1,
                ResolvedTouchPresent {
                    gate_epoch: 0,
                    timing: TouchPresentTiming::unavailable(2, 1)
                }
            ),
            (
                2,
                ResolvedTouchPresent {
                    gate_epoch: 5,
                    timing: TouchPresentTiming::unavailable(3, 3)
                }
            ),
            (
                1,
                ResolvedTouchPresent {
                    gate_epoch: 0,
                    timing: TouchPresentTiming::unavailable(4, 1)
                }
            ),
        ]
    );

    // 3. 16-slot ring wrap evicts oldest pending entry tagged with its original owner.
    for i in 0..MAX_PENDING_PRESENTS {
        let seq = 10 + i as u64;
        let owner = if i == 0 || i == 15 { 10 } else { 20 };
        let (id, ev) =
            tracker.alloc_and_record(owner, 0, seq, None, now, t0_ns + (i as u64) * 8_000_000);
        assert!(ev.is_none());
        if i == 0 || i == 1 || i == 15 {
            assert!(tracker.attach_touch(
                owner,
                id,
                pending(seq, 7, (i + 1) as u32, t0_ns, t0_ns - 1_000)
            ));
        }
    }
    let (_id17, ev17) = tracker.alloc_and_record(20, 0, 26, None, now, t0_ns + 200_000_000);
    assert_eq!(
        ev17,
        Some((
            10,
            ResolvedTouchPresent {
                gate_epoch: 7,
                timing: TouchPresentTiming::discarded(10, 1)
            }
        ))
    );

    // 4. `drain_discarded_for_owner(20)` drains only owner 20, leaving owner 10 untouched.
    let mut drained_20 = Vec::new();
    tracker.drain_discarded_for_owner(20, |item| drained_20.push((item.gate_epoch, item.timing)));
    assert_eq!(drained_20, vec![(7, TouchPresentTiming::discarded(11, 2))]);
    assert!(!tracker.has_pending_for_owner(20));
    assert!(tracker.has_pending_for_owner(10));

    // 5. `drain_discarded_and_clear` yields remaining owner 10 entries in oldest-to-newest order.
    let mut drained_all = Vec::new();
    tracker.drain_discarded_and_clear(|owner, item| drained_all.push((owner, item.timing)));
    assert_eq!(
        drained_all,
        vec![(10, TouchPresentTiming::discarded(25, 16))]
    );
    assert!(!tracker.has_pending());
}

#[test]
fn shared_display_timing_isolates_pages_routes_evictions_and_flushes_per_owner() {
    let gate_a = FrameGate::new(true);
    let gate_b = FrameGate::new(true);
    let ep_a = gate_a.state().1;
    let ep_b = gate_b.state().1;
    let (_obs_a, reports_a, owner_a, log_a) = make_reports(&gate_a, "page-a");
    let (_obs_b, reports_b, owner_b, log_b) = make_reports(&gate_b, "page-b");
    assert_ne!(owner_a, owner_b);

    let shared = SharedDisplayTiming::new_handle();
    let mut tel_a = AndroidGpuTelemetry::new();
    let mut tel_b = AndroidGpuTelemetry::new();
    tel_a.bind_display_timing(owner_a, &shared);
    tel_b.bind_display_timing(owner_b, &shared);

    let now = crate::time::now();
    let t0_ns = 9_000_000_000u64;

    // 1. Interleaved page submissions receive distinct monotonic `present_id`s and route strictly.
    let id_a0 = shared
        .borrow_mut()
        .record_present_submitted(
            1,
            owner_a,
            ep_a,
            || reports_a.observation_slot(),
            0,
            None,
            now,
            t0_ns,
        )
        .unwrap();
    let id_b0 = shared
        .borrow_mut()
        .record_present_submitted(
            1,
            owner_b,
            ep_b,
            || reports_b.observation_slot(),
            0,
            None,
            now,
            t0_ns + 8_000_000,
        )
        .unwrap();
    assert_ne!(id_a0, id_b0);
    assert!(shared.borrow_mut().attach_touch(
        owner_a,
        id_a0,
        pending(0, ep_a, 2, t0_ns + 1_000_000, t0_ns)
    ));
    assert!(shared.borrow_mut().attach_touch(
        owner_b,
        id_b0,
        pending(0, ep_b, 5, t0_ns + 9_000_000, t0_ns + 8_000_000)
    ));
    shared.borrow_mut().ingest(
        &[
            sample(id_a0, t0_ns + 4_000_000),
            sample(id_b0, t0_ns + 12_000_000),
        ],
        t0_ns + 13_000_000,
    );
    // Page B is drawing seq 0 inline -> defer only (owner_b, 0, ep_b); page A gets its events now!
    let deferred_b = SharedDisplayTiming::deliver_all(&shared, Some((owner_b, 0, ep_b)));
    assert_eq!(
        deferred_b.map(|d| (d.gate_epoch, d.timing.seq, d.timing.sample_count)),
        Some((ep_b, 0, 5))
    );
    assert!(matches!(
        log_a.borrow().as_slice(),
        [ObsLog::PresentedTime(pt), ObsLog::TouchPresented(tp)]
            if pt.seq == 0 && tp.seq == 0 && tp.sample_count == 2 && tp.status == TouchPresentStatus::Presented
    ));
    assert_eq!(
        *log_b.borrow(),
        vec![ObsLog::PresentedTime(CompletedPresentTime {
            seq: 0,
            present_dt_us: Some(8_000),
            target_lag_us: None
        })]
    );
    deliver_sync_touch_present(&reports_b, deferred_b);
    assert_eq!(log_b.borrow().len(), 2);

    // 2. Closing page B discards only page B's unresolved frames; page A stays resolvable.
    log_a.borrow_mut().clear();
    log_b.borrow_mut().clear();
    let id_a1 = shared
        .borrow_mut()
        .record_present_submitted(
            1,
            owner_a,
            ep_a,
            || reports_a.observation_slot(),
            1,
            None,
            now,
            t0_ns,
        )
        .unwrap();
    let id_b1 = shared
        .borrow_mut()
        .record_present_submitted(
            1,
            owner_b,
            ep_b,
            || reports_b.observation_slot(),
            1,
            None,
            now,
            t0_ns,
        )
        .unwrap();
    assert!(shared.borrow_mut().attach_touch(
        owner_a,
        id_a1,
        pending(1, ep_a, 1, t0_ns, t0_ns - 1_000)
    ));
    assert!(shared.borrow_mut().attach_touch(
        owner_b,
        id_b1,
        pending(1, ep_b, 3, t0_ns, t0_ns - 1_000)
    ));
    tel_b.flush_discarded_touch_presents();
    assert_eq!(
        *log_b.borrow(),
        vec![ObsLog::TouchPresented(TouchPresentTiming::discarded(1, 3))]
    );
    assert!(log_a.borrow().is_empty());
    shared.borrow_mut().ingest(
        &[
            sample(id_a1, t0_ns + 5_000_000),
            sample(id_b1, t0_ns + 6_000_000),
        ],
        t0_ns + 6_000_000,
    );
    let _ = SharedDisplayTiming::deliver_all(&shared, None);
    assert_eq!(log_a.borrow().len(), 2);
    assert_eq!(log_b.borrow().len(), 1);

    // 3. Disabling page B (`clear_pending`) drops page B silently without affecting page A.
    log_a.borrow_mut().clear();
    log_b.borrow_mut().clear();
    let id_a2 = shared
        .borrow_mut()
        .record_present_submitted(
            1,
            owner_a,
            ep_a,
            || reports_a.observation_slot(),
            2,
            None,
            now,
            t0_ns,
        )
        .unwrap();
    let id_b2 = shared
        .borrow_mut()
        .record_present_submitted(
            1,
            owner_b,
            ep_b,
            || reports_b.observation_slot(),
            2,
            None,
            now,
            t0_ns,
        )
        .unwrap();
    assert!(shared.borrow_mut().attach_touch(
        owner_a,
        id_a2,
        pending(2, ep_a, 1, t0_ns, t0_ns - 1_000)
    ));
    assert!(shared.borrow_mut().attach_touch(
        owner_b,
        id_b2,
        pending(2, ep_b, 1, t0_ns, t0_ns - 1_000)
    ));
    tel_b.clear_pending();
    // Swapchain flush discards remaining page A (delivered because gate_a is live at ep_a) and
    // skips page B (already cleared).
    let slot_opt = Some(Rc::clone(&shared));
    flush_shared_display_timing(&slot_opt);
    assert_eq!(
        *log_a.borrow(),
        vec![ObsLog::TouchPresented(TouchPresentTiming::discarded(2, 1))]
    );
    assert!(log_b.borrow().is_empty());

    // 4. Swapchain generation change / flush suppresses owners whose gate rotated.
    log_a.borrow_mut().clear();
    log_b.borrow_mut().clear();
    let id_a3 = shared
        .borrow_mut()
        .record_present_submitted(
            2,
            owner_a,
            ep_a,
            || reports_a.observation_slot(),
            3,
            None,
            now,
            t0_ns,
        )
        .unwrap();
    let id_b3 = shared
        .borrow_mut()
        .record_present_submitted(
            2,
            owner_b,
            ep_b,
            || reports_b.observation_slot(),
            3,
            None,
            now,
            t0_ns,
        )
        .unwrap();
    assert!(shared.borrow_mut().attach_touch(
        owner_a,
        id_a3,
        pending(3, ep_a, 1, t0_ns, t0_ns - 1_000)
    ));
    assert!(shared.borrow_mut().attach_touch(
        owner_b,
        id_b3,
        pending(3, ep_b, 4, t0_ns, t0_ns - 1_000)
    ));
    gate_a.set_enabled(false);
    gate_a.set_enabled(true); // rotated epoch -> page A's stale epoch must be suppressed!
    flush_shared_display_timing(&slot_opt);
    assert!(log_a.borrow().is_empty());
    assert_eq!(
        *log_b.borrow(),
        vec![ObsLog::TouchPresented(TouchPresentTiming::discarded(3, 4))]
    );

    // 5. Ring wrap eviction triggered by page B routes `Discarded` back to evicted owner page A.
    log_a.borrow_mut().clear();
    log_b.borrow_mut().clear();
    let ep_a2 = gate_a.state().1;
    let id_first = shared
        .borrow_mut()
        .record_present_submitted(
            3,
            owner_a,
            ep_a2,
            || reports_a.observation_slot(),
            10,
            None,
            now,
            t0_ns,
        )
        .unwrap();
    assert!(shared.borrow_mut().attach_touch(
        owner_a,
        id_first,
        pending(10, ep_a2, 7, t0_ns, t0_ns - 1_000)
    ));
    for i in 1..=MAX_PENDING_PRESENTS {
        let _ = shared
            .borrow_mut()
            .record_present_submitted(
                3,
                owner_b,
                ep_b,
                || reports_b.observation_slot(),
                100 + i as u64,
                None,
                now,
                t0_ns,
            )
            .unwrap();
    }
    let _ = SharedDisplayTiming::deliver_all(&shared, None);
    assert_eq!(
        *log_a.borrow(),
        vec![ObsLog::TouchPresented(TouchPresentTiming::discarded(10, 7))]
    );
    assert!(log_b.borrow().is_empty());
}

#[test]
fn sync_touch_presented_checks_live_epoch_and_unchanged_skipped_order() {
    let gate = FrameGate::new(true);
    let epoch0 = gate.state().1;
    let (obs, mut reports, owner_id, log) = make_reports(&gate, "main");
    let mut touch_slot: Option<Box<TouchLatencyTracker>> = None;
    let now = crate::time::now();
    let t0_ns = 9_000_000_000u64;

    // 1. Unarmed draw emits RedrawEnd -> TouchEncoded -> Encoded -> TouchPresented(Unavailable).
    let mut scope = obs.enter_frame(&mut reports);
    let saved = scope.saved_attempt();
    touch_slot
        .get_or_insert_with(|| Box::new(TouchLatencyTracker::new()))
        .on_touch(epoch0, (t0_ns - 1_000_000) as i64, now, t0_ns);
    latch_touch_latency(&mut touch_slot, &reports);
    let (enc, sync_pt) =
        stage_touch_drawn(&mut touch_slot, None, owner_id, epoch0, 0, Some(now), None);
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
        ] if te.seq == 0 && tp.seq == 0 && tp.status == TouchPresentStatus::Unavailable
    ));

    // 2. Unchanged & Skipped emit TouchEncoded before Encoded with no TouchPresented.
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

    // 3. Disabled gate clears tracker without emitting.
    log.borrow_mut().clear();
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

    // 4. Disabling + re-enabling the gate INSIDE `Encoded` suppresses stale synchronous `TouchPresented`.
    let gate_rot = FrameGate::new(true);
    let gate_cb = gate_rot.clone();
    let seen = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let seen_cb = Rc::clone(&seen);
    let app = App::new(AppSpec::new("Rotate", (360.0, 800.0), || (), |_, _| el()))
        .on_frame_observation_when(gate_rot.clone(), move |ev| match ev {
            FrameObservation::TouchEncoded(_) => seen_cb.borrow_mut().push("TouchEncoded"),
            FrameObservation::Encoded(_) => {
                seen_cb.borrow_mut().push("Encoded");
                gate_cb.set_enabled(false);
                gate_cb.set_enabled(true);
            }
            FrameObservation::TouchPresented(_) => seen_cb.borrow_mut().push("TouchPresented"),
            _ => {}
        });
    let mut stack = make_stack();
    stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);
    let _ = stack.pump();
    stack.touch(1, TouchPhase::Started, 10.0, 10.0, 0.0);
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(*seen.borrow(), vec!["TouchEncoded", "Encoded"]);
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
                sink.borrow_mut().push(ObsLog::TouchPresented(*t));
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

    // 1. Disabled gate: stale touch must not leak once enabled.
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

    // 2. Enabled gate: batched 3 samples -> RedrawEnd -> TouchEncoded -> Encoded -> TouchPresented.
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

#[test]
fn presented_time_suppresses_stale_epoch_and_unobserved_offload_harvest_predicate() {
    let gate_a = FrameGate::new(true);
    let ep_a0 = gate_a.state().1;
    let (_obs_a, reports_a, owner_a, log_a) = make_reports(&gate_a, "page-a");
    let now = crate::time::now();
    let t0_ns = 12_000_000_000u64;

    // 1. `should_harvest_display_timings` is false until a pending entry exists, and false once
    //    ingested into ready buffers (while `has_pending` stays true so offloaded settle delivers).
    let mut slot_opt = None;
    assert!(!should_harvest_display_timings(&slot_opt, true));
    let shared = SharedDisplayTiming::new_handle();
    slot_opt = Some(Rc::clone(&shared));
    assert!(!should_harvest_display_timings(&slot_opt, true));

    let id_stale = shared
        .borrow_mut()
        .record_present_submitted(
            1,
            owner_a,
            ep_a0,
            || reports_a.observation_slot(),
            0,
            None,
            now,
            t0_ns,
        )
        .unwrap();
    assert!(should_harvest_display_timings(&slot_opt, true));
    assert!(!should_harvest_display_timings(&slot_opt, false));

    // 2. Rotate `gate_a` (off -> on) before delivering: stale `PresentedTime` MUST be suppressed!
    shared
        .borrow_mut()
        .ingest(&[sample(id_stale, t0_ns + 5_000_000)], t0_ns + 5_000_000);
    assert!(!should_harvest_display_timings(&slot_opt, true));
    assert!(shared.borrow().has_pending());
    gate_a.set_enabled(false);
    gate_a.set_enabled(true);
    let ep_a1 = gate_a.state().1;
    assert_ne!(ep_a0, ep_a1);
    let _ = SharedDisplayTiming::deliver_all(&shared, None);
    assert!(
        log_a.borrow().is_empty(),
        "stale PresentedTime must not cross gate epoch rotation"
    );

    // 3. Rotating `gate_a` before ingest also suppresses stale `PresentedTime`, while a fresh
    //    present recorded at `ep_a1` is delivered cleanly.
    let id_stale2 = shared
        .borrow_mut()
        .record_present_submitted(
            1,
            owner_a,
            ep_a0,
            || reports_a.observation_slot(),
            1,
            None,
            now,
            t0_ns + 8_000_000,
        )
        .unwrap();
    let id_fresh = shared
        .borrow_mut()
        .record_present_submitted(
            1,
            owner_a,
            ep_a1,
            || reports_a.observation_slot(),
            2,
            None,
            now,
            t0_ns + 16_000_000,
        )
        .unwrap();
    shared.borrow_mut().ingest(
        &[
            sample(id_stale2, t0_ns + 12_000_000),
            sample(id_fresh, t0_ns + 20_000_000),
        ],
        t0_ns + 21_000_000,
    );
    let _ = SharedDisplayTiming::deliver_all(&shared, None);
    assert_eq!(
        *log_a.borrow(),
        vec![ObsLog::PresentedTime(CompletedPresentTime {
            seq: 2,
            present_dt_us: Some(8_000),
            target_lag_us: None,
        })]
    );
}
