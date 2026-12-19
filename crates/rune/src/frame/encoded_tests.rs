//! `App::on_frame_encoded`: reports carry what the window said, and reporting decides nothing.
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use super::*;
use crate::{App, AppSpec, WindowSpec};

type Log = Rc<RefCell<Vec<FrameEncoded>>>;

fn logging() -> (Log, OnFrameEncoded) {
    let log = Log::default();
    let sink = log.clone();
    (log, Box::new(move |f: &FrameEncoded| sink.borrow_mut().push(f.clone())))
}

#[test]
fn reports_number_each_frame_of_their_window() {
    let (log, hook) = logging();
    let mut reports = FrameReports::new(Some(hook), Some("main"));
    let target = crate::time::now() + Duration::from_millis(8);
    let started = crate::time::now();
    let encoded = reports.stamp();
    assert!(encoded.is_some(), "a hook takes the encode time");
    reports.drawn(encoded, Some(target), started, 0.0);
    reports.unchanged(Some(target));
    reports.skipped(FrameSkip::Covered);
    let log = log.borrow();
    let seen: Vec<_> = log.iter().map(|f| (f.seq(), f.outcome(), f.window(), f.presents_at())).collect();
    assert_eq!(seen, vec![
        (0, FrameOutcome::Drawn, Some("main"), Some(target)),
        (1, FrameOutcome::Unchanged, Some("main"), Some(target)),
        (2, FrameOutcome::Skipped, Some("main"), None),
    ]);
    assert_eq!(log[0].at(), encoded.unwrap(), "a drawn frame reports when encoding finished");
    assert!(log[1].at() >= log[0].at() && log[2].at() >= log[1].at());
}

#[test]
fn a_drawn_frame_splits_its_work_into_update_and_encode() {
    let (log, hook) = logging();
    let mut reports = FrameReports::new(Some(hook), Some("main"));
    let started = crate::time::now();
    let encoded = started + Duration::from_millis(5);
    reports.drawn(Some(encoded), None, started, 2.0);
    // A clock step can put the stamp before the update ended: encode time is never negative.
    reports.drawn(Some(started), None, started, 2.0);
    reports.unchanged(None);
    reports.skipped(FrameSkip::Covered);
    let log = log.borrow();
    assert_eq!(log[0].update_ms(), Some(2.0));
    assert!((log[0].encode_ms().unwrap() - 3.0).abs() < 1e-9, "{:?}", log[0].encode_ms());
    assert_eq!(log[1].encode_ms(), Some(0.0));
    assert_eq!(log[0].started(), Some(started), "a drawn frame says when it started");
    for f in &log[2..] {
        assert_eq!((f.update_ms(), f.encode_ms(), f.started()), (None, None, None), "{:?} frames did no work to time", f.outcome());
    }
}

#[test]
fn reports_carry_the_display_refresh_the_host_last_set() {
    let (log, hook) = logging();
    let mut reports = FrameReports::new(Some(hook), Some("main"));
    assert!(reports.wanted());
    reports.skipped(FrameSkip::Covered);
    reports.set_refresh(Some(120.0));
    reports.unchanged(None);
    reports.drawn(reports.stamp(), None, crate::time::now(), 0.0);
    reports.set_refresh(Some(0.0));
    reports.skipped(FrameSkip::Covered);
    let hz: Vec<_> = log.borrow().iter().map(FrameEncoded::refresh_hz).collect();
    assert_eq!(hz, vec![None, Some(120.0), Some(120.0), None], "a rate that isn't one reads as unknown");
}

#[test]
fn without_a_hook_nothing_is_timed_or_counted() {
    let mut reports = FrameReports::new(None, Some("main"));
    assert_eq!(reports.stamp(), None);
    reports.drawn(None, None, crate::time::now(), 1.0);
    reports.unchanged(None);
    reports.skipped(FrameSkip::Covered);
    reports.set_refresh(Some(60.0));
    assert!(!reports.wanted());
    assert!(reports.is_inactive());
}

#[test]
fn a_window_spec_keeps_its_app_s_hook_until_it_sets_its_own() {
    fn spec() -> AppSpec<()> { AppSpec::new("test", (100.0, 100.0), || (), |_, _| crate::el()) }
    let calls = Rc::new(RefCell::new(Vec::new()));
    let (app_calls, window_calls) = (calls.clone(), calls.clone());
    let window = WindowSpec::from_app("main", App::new(spec()).on_frame_encoded(move |_| app_calls.borrow_mut().push("app")));
    let mut reports = FrameReports::new(window.app.on_frame_encoded, Some("main"));
    reports.skipped(FrameSkip::Covered);
    let window = WindowSpec::from_app("main", App::new(spec()).on_frame_encoded(|_| unreachable!()))
        .on_frame_encoded(move |_| window_calls.borrow_mut().push("window"));
    let mut reports = FrameReports::new(window.app.on_frame_encoded, Some("main"));
    reports.skipped(FrameSkip::Covered);
    assert!(WindowSpec::new("plain", spec()).app.on_frame_encoded.is_none());
    assert_eq!(*calls.borrow(), vec!["app", "window"]);
}

#[test]
fn a_drawn_frame_s_inspector_reads_the_runtime_it_presented() {
    fn spec() -> AppSpec<u32> { AppSpec::new("test", (100.0, 100.0), || 7, |_, _| crate::el().key("box").size(20.0, 20.0)) }
    let seen = Rc::new(RefCell::new(Vec::new()));
    let sink = seen.clone();
    let mut window = WindowSpec::from_app("main", App::new(spec()).on_frame_drawn(move |rt| {
        sink.borrow_mut().push((rt.state, rt.elements().iter().any(|e| e.key.as_deref() == Some("box"))));
    }));
    let mut rt = crate::Runtime::new(7u32, |_, _| crate::el().key("box").size(20.0, 20.0), (100.0, 100.0), crate::Env::new(true, 1.0));
    rt.frame(0.0);
    if let Some(hook) = window.app.on_frame_drawn.as_mut() { hook(&rt); }
    assert_eq!(*seen.borrow(), vec![(7, true)]);
    assert!(WindowSpec::new("plain", spec()).app.on_frame_drawn.is_none(), "without one, inspecting is an Option check");
}

#[test]
fn drawn_with_present_reports_present_return_and_urgent_admission() {
    let (log, hook) = logging();
    let mut reports = FrameReports::new(Some(hook), Some("main"));
    let started = crate::time::now();
    let encoded = started + Duration::from_millis(2);
    let present_returned = encoded + Duration::from_micros(400);

    reports.drawn_with_present(Some(encoded), Some(present_returned), None, started, 1.0, true);
    reports.drawn_with_present(Some(encoded), Some(present_returned), Some(started + Duration::from_millis(8)), started, 1.0, false);
    reports.unchanged(None);
    reports.skipped(FrameSkip::Covered);

    let log = log.borrow();
    assert_eq!(log[0].started(), Some(started));
    assert_eq!(log[0].at(), encoded);
    assert_eq!(log[0].present_returned(), Some(present_returned));
    assert!(log[0].urgent_admitted());
    assert_eq!(log[0].presents_at(), None);

    assert_eq!(log[1].present_returned(), Some(present_returned));
    assert!(!log[1].urgent_admitted());

    for f in &log[2..] {
        assert_eq!(f.present_returned(), None);
        assert!(!f.urgent_admitted());
    }
}

#[test]
fn per_window_input_to_frame_isolates_windows_coalesces_preserves_post_latch_and_clears_on_pause() {
    let (log_a, hook_a) = logging();
    let (log_b, hook_b) = logging();
    let mut win_a = FrameReports::new(Some(hook_a), Some("A"));
    let mut win_b = FrameReports::new(Some(hook_b), Some("B"));

    let t0 = crate::time::now();
    // 1. Click window A, draw B then A: B sees None, A sees dispatch-to-encode duration (even >500ms stall!).
    win_a.note_input_dispatch(t0);
    win_b.latch_input();
    win_b.drawn(Some(t0 + Duration::from_millis(5)), None, t0 + Duration::from_millis(3), 1.0);
    win_a.latch_input();
    win_a.drawn(Some(t0 + Duration::from_millis(650)), None, t0 + Duration::from_millis(640), 5.0);

    // 2. Multi-input coalescing before latch keeps latest; arrival AFTER latch carries to next frame!
    let t1 = t0 + Duration::from_secs(1);
    win_a.note_input_dispatch(t1);
    win_a.note_input_dispatch(t1 + Duration::from_millis(4));
    win_a.latch_input();
    // Same-timestamp or later arrival after latch stays for next frame!
    win_a.note_input_dispatch(t1 + Duration::from_millis(10));
    win_a.drawn(Some(t1 + Duration::from_millis(12)), None, t1 + Duration::from_millis(5), 2.0);
    // Next frame consumes the post-latch arrival, and the frame after has None.
    win_a.latch_input();
    win_a.drawn(Some(t1 + Duration::from_millis(25)), None, t1 + Duration::from_millis(20), 2.0);
    win_a.latch_input();
    win_a.drawn(Some(t1 + Duration::from_millis(40)), None, t1 + Duration::from_millis(35), 2.0);

    // 3. Same-timestamp distinct inputs pair independently across frames.
    let same = t0 + Duration::from_secs(2);
    win_a.note_input_dispatch(same);
    win_a.latch_input();
    win_a.note_input_dispatch(same);
    win_a.drawn(Some(same + Duration::from_millis(3)), None, same, 1.0);
    win_a.latch_input();
    win_a.drawn(Some(same + Duration::from_millis(9)), None, same + Duration::from_millis(5), 1.0);

    // 4. Window destruction/reopen (`clear_input`) drops pending input.
    win_a.note_input_dispatch(t0 + Duration::from_secs(3));
    win_a.clear_input();
    win_a.latch_input();
    win_a.drawn(Some(t0 + Duration::from_secs(3) + Duration::from_millis(10)), None, t0 + Duration::from_secs(3), 1.0);

    assert_eq!(log_b.borrow()[0].input_to_frame(), None);
    let a = log_a.borrow();
    assert_eq!(a[0].input_to_frame(), Some(Duration::from_millis(650)));
    assert_eq!(a[1].input_to_frame(), Some(Duration::from_millis(8)));
    assert_eq!(a[2].input_to_frame(), Some(Duration::from_millis(15)));
    assert_eq!(a[3].input_to_frame(), None);
    assert_eq!(a[4].input_to_frame(), Some(Duration::from_millis(3)));
    assert_eq!(a[5].input_to_frame(), Some(Duration::from_millis(9)));
    assert_eq!(a[6].input_to_frame(), None);

    // 5. Gated observation pause/resume clears stale input even with zero frames while off.
    let gate = crate::FrameGate::new(true);
    let obs_seen = Rc::new(RefCell::new(Vec::<Option<Duration>>::new()));
    let o_ref = obs_seen.clone();
    let slot = crate::frame::stage::ObservationSlot::new(crate::frame::stage::ObservationRegistration {
        gate: gate.clone(),
        hook: Box::new(move |obs| {
            if let crate::FrameObservation::Encoded(f) = obs {
                o_ref.borrow_mut().push(f.input_to_frame());
            }
        }),
    });
    let mut gated = FrameReports::with_observability(None, true, Some(slot), Some("G"));
    gated.note_input_dispatch(t0);
    gate.set_enabled(false);
    gate.set_enabled(true);
    gated.begin_attempt(Some(gate.state()));
    gated.latch_input();
    gated.drawn(Some(t0 + Duration::from_secs(5)), None, t0 + Duration::from_secs(5), 1.0);
    assert_eq!(*obs_seen.borrow(), vec![None]);
}
#[test]
fn unchanged_and_skipped_frames_retire_stale_input_and_drawn_carries_cache_counts() {
    let (log, hook) = logging();
    let mut reports = FrameReports::new(Some(hook), Some("main"));
    let t0 = crate::time::now();

    // Unchanged retires latched input while preserving post-latch arrival for the next Drawn frame.
    reports.note_input_dispatch(t0);
    reports.latch_input();
    reports.note_input_dispatch(t0 + Duration::from_millis(20));
    reports.unchanged(None);
    reports.latch_input();
    reports.drawn(Some(t0 + Duration::from_millis(30)), None, t0 + Duration::from_millis(25), 1.0);

    // Skipped drops stale input so a frame 30s later does not report a 30,000ms spike.
    reports.note_input_dispatch(t0 + Duration::from_secs(1));
    reports.skipped(FrameSkip::Covered);
    reports.latch_input();
    let mut counts = FrameCacheCounts::default();
    counts.memo_hits = 99;
    counts.memo_misses = 1;
    counts.paint_hits = 48;
    counts.paint_misses = 2;
    reports.set_cache_counts(counts);
    reports.drawn(Some(t0 + Duration::from_secs(31)), None, t0 + Duration::from_secs(31), 0.5);

    // Web unchanged (no report) also retires latched input.
    reports.note_input_dispatch(t0 + Duration::from_secs(40));
    reports.latch_input();
    reports.record_unchanged_no_report(Default::default());
    reports.latch_input();
    reports.drawn(Some(t0 + Duration::from_secs(60)), None, t0 + Duration::from_secs(60), 0.5);

    // Missing `at` timestamp still advances seq continuously.
    let seq_missing = reports.drawn(None, None, t0 + Duration::from_secs(61), 0.5);
    assert_eq!(seq_missing, Some(5));
    assert_eq!(reports.next_seq(), Some(6));

    let log = log.borrow();
    assert_eq!(log[0].outcome(), FrameOutcome::Unchanged);
    assert_eq!(log[0].input_to_frame(), None);
    assert_eq!(log[0].cache_counts(), None);
    assert_eq!(log[1].outcome(), FrameOutcome::Drawn);
    assert_eq!(log[1].input_to_frame(), Some(Duration::from_millis(10)));
    assert_eq!(log[2].outcome(), FrameOutcome::Skipped);
    assert_eq!(log[3].outcome(), FrameOutcome::Drawn);
    assert_eq!(log[3].input_to_frame(), None);
    assert_eq!(log[3].cache_counts(), Some(counts));
    assert_eq!(log[4].outcome(), FrameOutcome::Drawn);
    assert_eq!(log[4].input_to_frame(), None);
}
#[test]
fn memo_and_cached_produce_real_miss_and_hit_counts_on_runtime() {
    let mut rt = crate::Runtime::new(
        0u32,
        |&ver, _| {
            let m = crate::memo("card", ver, || crate::el().size(20.0, 20.0));
            let c = crate::memo::cached((0x1234, u64::from(ver)), || crate::el().size(10.0, 10.0));
            crate::el().child(m).child(c)
        },
        (100.0, 100.0),
        crate::Env::new(true, 1.0),
    );

    // Cold first build: 1 memo miss + 1 cached miss = 2 misses, 0 hits.
    rt.frame(0.0);
    let cold = rt.core().cache_counts();
    assert_eq!(cold.memo_hits, 0);
    assert_eq!(cold.memo_misses, 2);
    assert!(cold.paint_hits + cold.paint_misses > 0);

    // Warm rebuild with same version (trigger commit via state mutation without changing `ver`?
    // Set state to 0 via update which marks dirty -> re-runs view with same `ver == 0` -> 2 hits!).
    rt.update(|_, _| {});
    rt.frame(0.016);
    let warm = rt.core().cache_counts();
    assert_eq!(warm.memo_hits, 2);
    assert_eq!(warm.memo_misses, 0);
    assert!(warm.paint_hits > 0, "warm frame should reuse painted nodes: {warm:?}");

    // Version change invalidates both: 2 misses, 0 hits.
    rt.update(|v, _| *v = 1);
    rt.frame(0.032);
    let bumped = rt.core().cache_counts();
    assert_eq!(bumped.memo_hits, 0);
    assert_eq!(bumped.memo_misses, 2);
}

#[test]
fn post_latch_input_after_idle_latch_is_not_attributed_to_already_stepped_frame() {
    let (log, hook) = logging();
    let mut reports = FrameReports::new(Some(hook), Some("main"));
    let t0 = crate::time::now();

    // Runtime steps with NO pending input (`Idle` -> `LatchedNone`).
    reports.latch_input();
    // An input arrives while GPU encode is still running (after latch!).
    reports.note_input_dispatch(t0 + Duration::from_millis(2));
    // Frame 0 finishes encoding: MUST NOT consume the post-latch input!
    reports.drawn(Some(t0 + Duration::from_millis(5)), None, t0, 1.0);

    // Frame 1 steps and encodes: MUST consume that post-latch input!
    reports.latch_input();
    reports.drawn(Some(t0 + Duration::from_millis(14)), None, t0 + Duration::from_millis(10), 1.0);

    let log = log.borrow();
    assert_eq!(log[0].input_to_frame(), None);
    assert_eq!(log[1].input_to_frame(), Some(Duration::from_millis(12)));
}
#[test]
fn skipped_reports_every_frame_skip_reason_and_none_for_drawn_and_unchanged() {
    use std::collections::HashSet;

    let (log, hook) = logging();
    let gate = crate::FrameGate::new(true);
    let obs_seen = Rc::new(RefCell::new(Vec::<(u64, FrameOutcome, Option<FrameSkip>)>::new()));
    let o_ref = obs_seen.clone();
    let slot = crate::frame::stage::ObservationSlot::new(crate::frame::stage::ObservationRegistration {
        gate: gate.clone(),
        hook: Box::new(move |obs| {
            if let crate::FrameObservation::Encoded(f) = obs {
                o_ref.borrow_mut().push((f.seq(), f.outcome(), f.skipped()));
            }
        }),
    });
    let mut reports = FrameReports::with_observability(Some(hook), false, Some(slot), Some("main"));
    let t0 = crate::time::now();

    let saved = reports.begin_attempt(Some(gate.state()));
    reports.drawn(Some(t0 + Duration::from_millis(2)), None, t0, 1.0);
    reports.end_attempt(saved);

    let saved = reports.begin_attempt(Some(gate.state()));
    reports.unchanged(None);
    reports.end_attempt(saved);

    for reason in [FrameSkip::Timeout, FrameSkip::Covered, FrameSkip::Surface] {
        let saved = reports.begin_attempt(Some(gate.state()));
        reports.skipped(reason);
        reports.end_attempt(saved);
    }

    let expected = vec![
        (0, FrameOutcome::Drawn, None),
        (1, FrameOutcome::Unchanged, None),
        (2, FrameOutcome::Skipped, Some(FrameSkip::Timeout)),
        (3, FrameOutcome::Skipped, Some(FrameSkip::Covered)),
        (4, FrameOutcome::Skipped, Some(FrameSkip::Surface)),
    ];
    let legacy: Vec<_> = log.borrow().iter().map(|f| (f.seq(), f.outcome(), f.skipped())).collect();
    assert_eq!(legacy, expected);
    assert_eq!(*obs_seen.borrow(), expected);
    for f in log.borrow().iter() {
        assert_eq!(f.skipped().is_some(), f.outcome() == FrameOutcome::Skipped);
        if f.outcome() == FrameOutcome::Skipped {
            assert_eq!(
                (f.presents_at(), f.started(), f.update_ms(), f.encode_ms(), f.present_returned(), f.cache_counts(), f.urgent_admitted()),
                (None, None, None, None, None, None, false),
            );
        }
    }

    // Verify Copy, Clone, Debug, PartialEq, Eq, and Hash on public `crate::FrameSkip`.
    let variants = [crate::FrameSkip::Timeout, crate::FrameSkip::Covered, crate::FrameSkip::Surface];
    let copied: crate::FrameSkip = variants[0];
    let cloned: crate::FrameSkip = copied;
    assert_eq!(copied, cloned);
    let set: HashSet<crate::FrameSkip> = variants.into_iter().collect();
    assert_eq!(set.len(), 3);
    assert_eq!(format!("{:?}", crate::FrameSkip::Timeout), "Timeout");
    assert_eq!(format!("{:?}", crate::FrameSkip::Covered), "Covered");
    assert_eq!(format!("{:?}", crate::FrameSkip::Surface), "Surface");
}

#[test]
fn frame_skip_classifies_every_internal_missed_variant() {
    use crate::window::Missed;
    assert_eq!(skip_from_missed(Missed::Timeout), FrameSkip::Timeout);
    assert_eq!(skip_from_missed(Missed::Occluded), FrameSkip::Covered);
    assert_eq!(skip_from_missed(Missed::Outdated), FrameSkip::Surface);
    assert_eq!(skip_from_missed(Missed::Unconfigured), FrameSkip::Surface);
}

#[test]
fn skipped_gate_off_advances_seq_without_emitting_and_gate_on_delivers_reason() {
    let gate = crate::FrameGate::new(false);
    let obs_seen = Rc::new(RefCell::new(Vec::<(u64, FrameOutcome, Option<FrameSkip>)>::new()));
    let o_ref = obs_seen.clone();
    let slot = crate::frame::stage::ObservationSlot::new(crate::frame::stage::ObservationRegistration {
        gate: gate.clone(),
        hook: Box::new(move |obs| {
            if let crate::FrameObservation::Encoded(f) = obs {
                o_ref.borrow_mut().push((f.seq(), f.outcome(), f.skipped()));
            }
        }),
    });
    let mut reports = FrameReports::with_observability(None, false, Some(slot), Some("main"));

    let saved = reports.begin_attempt(Some(gate.state()));
    reports.skipped(FrameSkip::Timeout);
    reports.end_attempt(saved);
    assert!(obs_seen.borrow().is_empty());
    assert_eq!(reports.next_seq(), Some(1));

    gate.set_enabled(true);
    let saved = reports.begin_attempt(Some(gate.state()));
    reports.skipped(FrameSkip::Surface);
    reports.end_attempt(saved);
    assert_eq!(*obs_seen.borrow(), vec![(1, FrameOutcome::Skipped, Some(FrameSkip::Surface))]);
}

#[test]
fn sampled_surfaces_skip_collection_when_unobserved_or_gate_off() {
    use std::num::NonZeroU64;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let sample = crate::SampledSurfaceFrame {
        surface_id: crate::NativeSurfaceId::from_non_zero(NonZeroU64::new(4).unwrap()),
        frame_id: 12,
    };
    let calls = Rc::new(AtomicUsize::new(0));
    let bump = || {
        let c = calls.clone();
        move |out: &mut Vec<crate::SampledSurfaceFrame>| {
            c.fetch_add(1, Ordering::Relaxed);
            out.push(sample);
        }
    };

    // No hook at all.
    let mut none = FrameReports::new(None, Some("main"));
    none.collect_sampled_surfaces(bump());
    assert_eq!(calls.load(Ordering::Relaxed), 0);

    // Only presentation sequence tracking (no on_frame_encoded hook or observation consumer).
    let mut seq_only = FrameReports::with_presented_seq(None, true, Some("main"));
    seq_only.collect_sampled_surfaces(bump());
    assert_eq!(calls.load(Ordering::Relaxed), 0);

    // Gated observer starts disabled: no collection while gate is off.
    let gate = crate::FrameGate::new(false);
    let obs_seen = Rc::new(RefCell::new(Vec::<Vec<crate::SampledSurfaceFrame>>::new()));
    let o_ref = obs_seen.clone();
    let slot = crate::frame::stage::ObservationSlot::new(crate::frame::stage::ObservationRegistration {
        gate: gate.clone(),
        hook: Box::new(move |obs| {
            if let crate::FrameObservation::Encoded(f) = obs {
                o_ref.borrow_mut().push(f.sampled_surfaces().to_vec());
            }
        }),
    });
    let mut gated = FrameReports::with_observability(None, true, Some(slot), Some("main"));
    let t0 = crate::time::now();
    let saved = gated.begin_attempt(Some(gate.state()));
    gated.collect_sampled_surfaces(bump());
    gated.drawn(gated.stamp(), None, t0, 0.2);
    gated.end_attempt(saved);
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    assert!(obs_seen.borrow().is_empty());

    // Enabling the gate collects once and delivers on FrameObservation::Encoded.
    gate.set_enabled(true);
    let saved = gated.begin_attempt(Some(gate.state()));
    gated.collect_sampled_surfaces(bump());
    let stamp = gated.stamp();
    assert!(stamp.is_some());
    gated.drawn(stamp, None, t0, 0.2);
    gated.end_attempt(saved);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(*obs_seen.borrow(), vec![vec![sample]]);
}

#[test]
fn sampled_surfaces_correlate_with_present_feedback_and_preserve_missing_timestamps() {
    use std::collections::HashMap;
    use std::num::NonZeroU64;

    let sid = crate::NativeSurfaceId::from_non_zero(NonZeroU64::new(7).unwrap());
    let frame_a = crate::SampledSurfaceFrame { surface_id: sid, frame_id: 1 };
    let frame_b = crate::SampledSurfaceFrame { surface_id: sid, frame_id: 2 };
    let frame_c = crate::SampledSurfaceFrame { surface_id: sid, frame_id: 3 };

    let (log, hook) = logging();
    let mut encoded = FrameReports::with_presented_seq(Some(hook), true, Some("player"));
    let presented_log = Rc::new(RefCell::new(Vec::<(u64, Option<crate::time::Instant>)>::new()));
    let p_ref = presented_log.clone();
    let mut presented = crate::frame::presented::FramePresentReports::new(
        Some(Box::new(move |p| p_ref.borrow_mut().push((p.seq(), p.presented_at())))),
        Some("player"),
    );
    let t0 = crate::time::now();
    let t = |ms: u64| t0 + Duration::from_millis(ms);

    // seq 0: Drawn with no sampled surfaces -> empty slice.
    let s0 = encoded.drawn(Some(t(1)), None, t(0), 0.2).unwrap();
    // seq 1 & seq 2: B drawn twice while UI changes (before presentation feedback arrives).
    encoded.collect_sampled_surfaces(|out| out.push(frame_b));
    let s1 = encoded.drawn(Some(t(2)), None, t(1), 0.2).unwrap();
    presented.push_pending(10, s1);
    encoded.collect_sampled_surfaces(|out| out.push(frame_b));
    let s2 = encoded.drawn(Some(t(3)), None, t(2), 0.2).unwrap();
    presented.push_pending(11, s2);
    // seq 3: Unchanged -> empty slice.
    encoded.unchanged(None);
    // seq 4: Skipped clears latched surface and never leaks into seq 5.
    encoded.collect_sampled_surfaces(|out| out.push(frame_c));
    encoded.skipped(FrameSkip::Covered);
    // seq 5: Drawn with no new surface -> empty slice (no leak from seq 4).
    let s5 = encoded.drawn(Some(t(5)), None, t(4), 0.2).unwrap();
    // seq 6: Drawn with missing stamp clears latched surface (no leak into seq 7).
    encoded.collect_sampled_surfaces(|out| out.push(frame_c));
    let _s6 = encoded.drawn(None, None, t(5), 0.2).unwrap();
    let s7 = encoded.drawn(Some(t(7)), None, t(6), 0.2).unwrap();

    // Nested attempt isolation: inner aborted attempt restores outer latched sample.
    let outer = encoded.begin_attempt(None);
    encoded.collect_sampled_surfaces(|out| out.push(frame_a));
    let inner = encoded.begin_attempt(None);
    encoded.collect_sampled_surfaces(|out| out.push(frame_c));
    encoded.end_attempt(inner);
    let s8 = encoded.drawn(Some(t(8)), None, t(7), 0.2).unwrap();
    encoded.end_attempt(outer);

    // Draw C later, then deliver presentation feedback for B's two earlier drawables.
    encoded.collect_sampled_surfaces(|out| out.push(frame_c));
    let s9 = encoded.drawn(Some(t(9)), None, t(8), 0.2).unwrap();
    presented.push_pending(12, s9);
    presented.apply_completions([(10, Some(t(16))), (11, None), (12, Some(t(32)))]);

    let by_seq: HashMap<u64, Vec<crate::SampledSurfaceFrame>> = log
        .borrow()
        .iter()
        .map(|f| (f.seq(), f.sampled_surfaces().to_vec()))
        .collect();
    assert!(by_seq[&s0].is_empty());
    assert_eq!(by_seq[&s1], vec![frame_b]);
    assert_eq!(by_seq[&s2], vec![frame_b]);
    assert!(by_seq[&3].is_empty());
    assert!(by_seq[&4].is_empty());
    assert!(by_seq[&s5].is_empty());
    assert!(by_seq[&s7].is_empty());
    assert_eq!(by_seq[&s8], vec![frame_a]);
    assert_eq!(by_seq[&s9], vec![frame_c]);
    assert_eq!(
        *presented_log.borrow(),
        vec![(s1, Some(t(16))), (s2, None), (s9, Some(t(32)))]
    );
}

#[test]
fn merge_sampled_surfaces_accumulates_deduplicated_shutter_subframes() {
    use std::num::NonZeroU64;

    let sid = |n| crate::NativeSurfaceId::from_non_zero(NonZeroU64::new(n).unwrap());
    let a = crate::SampledSurfaceFrame { surface_id: sid(1), frame_id: 10 };
    let b = crate::SampledSurfaceFrame { surface_id: sid(2), frame_id: 20 };
    let c = crate::SampledSurfaceFrame { surface_id: sid(1), frame_id: 11 };

    let mut unobserved = FrameReports::new(None, Some("shutter"));
    let mut called = false;
    unobserved.merge_sampled_surfaces(|out| {
        called = true;
        out.push(a);
    });
    assert!(!called);

    let (log, hook) = logging();
    let mut reports = FrameReports::new(Some(hook), Some("shutter"));
    let t0 = crate::time::now();
    let saved = reports.begin_attempt(None);
    reports.merge_sampled_surfaces(|out| out.push(a));
    reports.merge_sampled_surfaces(|out| out.extend([b, a]));
    reports.merge_sampled_surfaces(|_| {});
    reports.merge_sampled_surfaces(|out| out.extend([c, b]));
    let s0 = reports.drawn(Some(t0 + Duration::from_millis(16)), None, t0, 1.0).unwrap();
    reports.end_attempt(saved);

    // Next averaged frame starts empty after the burst finishes reporting.
    let saved = reports.begin_attempt(None);
    reports.merge_sampled_surfaces(|out| out.push(c));
    let s1 = reports.drawn(Some(t0 + Duration::from_millis(32)), None, t0, 1.0).unwrap();
    reports.end_attempt(saved);

    let entries = log.borrow();
    assert_eq!(entries[s0 as usize].sampled_surfaces(), &[a, b, c]);
    assert_eq!(entries[s1 as usize].sampled_surfaces(), &[c]);
}

#[test]
fn skipped_frames_report_retired_input_and_isolate_buffered_worker_skips() {
    let (log, hook) = logging();
    let mut reports = FrameReports::new(Some(hook), Some("main"));
    let t0 = crate::time::now();
    let ms = |n: u64| t0 + Duration::from_millis(n);

    // 1. Timeout with no input (`Idle` and `LatchedNone { next: None }`) -> `false`.
    reports.skipped(FrameSkip::Timeout);
    reports.latch_input();
    reports.skipped(FrameSkip::Timeout);

    // 2. Pre-latch input (`Pending`) -> `Timeout` clears it and reports `true`; repeat is `false`.
    reports.note_input_dispatch(ms(10));
    reports.skipped(FrameSkip::Timeout);
    reports.skipped(FrameSkip::Timeout);
    reports.latch_input();
    reports.drawn(Some(ms(28)), None, ms(26), 1.0);

    // 3. Latched + post-latch input coalesced into one retired-input skip (`true`); both cleared.
    reports.note_input_dispatch(ms(40));
    reports.latch_input();
    reports.note_input_dispatch(ms(46));
    reports.skipped(FrameSkip::Timeout);
    reports.latch_input();
    reports.drawn(Some(ms(60)), None, ms(58), 1.0);

    // 4. Latched-only (`Latched { next: None }`) and idle-latched post-latch (`LatchedNone { Some }`).
    reports.note_input_dispatch(ms(70));
    reports.latch_input();
    reports.skipped(FrameSkip::Timeout);
    reports.latch_input();
    reports.note_input_dispatch(ms(80));
    reports.skipped(FrameSkip::Timeout);
    reports.latch_input();
    reports.drawn(Some(ms(95)), None, ms(93), 1.0);

    // 5. `Covered` and `Surface` also clear and report `true`; `Unchanged` reports `false`.
    reports.note_input_dispatch(ms(100));
    reports.skipped(FrameSkip::Covered);
    reports.latch_input();
    reports.drawn(Some(ms(30_100)), None, ms(30_100), 0.5);
    reports.note_input_dispatch(ms(30_200));
    reports.skipped(FrameSkip::Surface);
    reports.skipped(FrameSkip::Surface);
    reports.note_input_dispatch(ms(30_300));
    reports.latch_input();
    reports.unchanged(None);

    // 6. Buffered worker timeout reports `false` without disturbing pending UI input; draw measures it.
    reports.note_input_dispatch(ms(30_400));
    reports.skipped_buffered(
        FrameSkip::Timeout,
        ms(30_405),
        crate::frame::stage::FrameExecPath::SkippedTimeout,
    );
    reports.latch_input();
    reports.drawn(Some(ms(30_414)), None, ms(30_412), 1.0);

    // 7. Subsequent new dispatch after a timeout-retired skip measures normally.
    reports.note_input_dispatch(ms(30_500));
    reports.skipped(FrameSkip::Timeout);
    reports.note_input_dispatch(ms(30_520));
    reports.latch_input();
    reports.drawn(Some(ms(30_531)), None, ms(30_529), 1.0);

    let got: Vec<_> = log
        .borrow()
        .iter()
        .map(|f| (f.outcome(), f.skipped(), f.retired_input(), f.input_to_frame()))
        .collect();
    assert_eq!(
        got,
        vec![
            (FrameOutcome::Skipped, Some(FrameSkip::Timeout), false, None),
            (FrameOutcome::Skipped, Some(FrameSkip::Timeout), false, None),
            (FrameOutcome::Skipped, Some(FrameSkip::Timeout), true, None),
            (FrameOutcome::Skipped, Some(FrameSkip::Timeout), false, None),
            (FrameOutcome::Drawn, None, false, None),
            (FrameOutcome::Skipped, Some(FrameSkip::Timeout), true, None),
            (FrameOutcome::Drawn, None, false, None),
            (FrameOutcome::Skipped, Some(FrameSkip::Timeout), true, None),
            (FrameOutcome::Skipped, Some(FrameSkip::Timeout), true, None),
            (FrameOutcome::Drawn, None, false, None),
            (FrameOutcome::Skipped, Some(FrameSkip::Covered), true, None),
            (FrameOutcome::Drawn, None, false, None),
            (FrameOutcome::Skipped, Some(FrameSkip::Surface), true, None),
            (FrameOutcome::Skipped, Some(FrameSkip::Surface), false, None),
            (FrameOutcome::Unchanged, None, false, None),
            (FrameOutcome::Skipped, Some(FrameSkip::Timeout), false, None),
            (FrameOutcome::Drawn, None, false, Some(Duration::from_millis(14))),
            (FrameOutcome::Skipped, Some(FrameSkip::Timeout), true, None),
            (FrameOutcome::Drawn, None, false, Some(Duration::from_millis(11))),
        ],
    );
}
