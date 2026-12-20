use super::*;
use std::sync::Mutex;

#[derive(Default)]
struct Fake(Mutex<Vec<Presented>>);
impl Source for Fake {
    fn take(&self, out: &mut Vec<Presented>) { out.append(&mut self.0.lock().unwrap()); }
}

fn written(out: &[u8]) -> Vec<rune_json::Value> {
    String::from_utf8_lossy(out).lines().map(|l| rune_json::parse_owned(l).unwrap()).collect()
}

#[test]
fn lines_wait_for_their_present_time_and_keep_their_order() {
    let start = crate::time::now();
    let ms = |n: u64| start + Duration::from_micros(n);
    let fake = Arc::new(Fake::default());
    let mut presents = Presents::new(fake.clone(), start);
    let mut out = Vec::new();
    presents.push(r#"{"t":1"#.into(), Some(1), false, &mut out);
    presents.push(r#"{"t":2"#.into(), Some(2), true, &mut out);
    assert!(out.is_empty(), "no line before its present time");
    // Frame 2's present arrives first; frame 1 still holds it back.
    fake.0.lock().unwrap().push((2, Some(ms(33_333))));
    presents.push(r#"{"t":3"#.into(), None, true, &mut out);
    assert!(out.is_empty() && presents.waiting());
    fake.0.lock().unwrap().extend([(1, Some(ms(25_000)))]);
    presents.push(r#"{"t":4"#.into(), Some(3), true, &mut out);
    let lines = written(&out);
    assert_eq!(lines.len(), 3, "frames 1–3 complete in order: {lines:?}");
    assert_eq!(lines[0]["present_ms"].as_f64(), Some(25.0));
    assert!(lines[0].get("present_dt_ms").is_none(), "the first present has no interval");
    assert_eq!(lines[1]["present_ms"], 33.333);
    assert_eq!(lines[1]["present_dt_ms"], 8.333);
    assert!(lines[2].get("present_ms").is_none(), "a frame without a drawable has no present field");
    fake.0.lock().unwrap().push((3, None));
    presents.flush(&mut out);
    let lines = written(&out);
    assert_eq!(lines[3]["t"], 4);
    assert!(lines[3]["present_ms"].is_null(), "a skipped drawable is null");
}

#[test]
fn idle_gaps_and_lost_presents_do_not_count_as_intervals() {
    let start = crate::time::now();
    let fake = Arc::new(Fake::default());
    let mut presents = Presents::new(fake.clone(), start);
    let mut out = Vec::new();
    presents.push(r#"{"t":0"#.into(), Some(1), false, &mut out);
    fake.0.lock().unwrap().push((1, Some(start)));
    // After idle: presented 500 ms later, no interval.
    presents.push(r#"{"t":500"#.into(), Some(2), false, &mut out);
    fake.0.lock().unwrap().push((2, Some(start + Duration::from_millis(500))));
    // Never reported: written without a present after WAIT_FRAMES later frames.
    presents.push(r#"{"t":508"#.into(), Some(3), true, &mut out);
    for k in 0..WAIT_FRAMES { presents.push(format!(r#"{{"t":{}"#, 600 + k), None, true, &mut out); }
    let lines = written(&out);
    assert_eq!(lines.len(), 3 + WAIT_FRAMES as usize);
    assert!(lines[1].get("present_dt_ms").is_none(), "an idle gap is not cadence");
    assert!(lines[2].get("present_ms").is_none(), "a present that never came is left out, not faked");
}

/// Frames `(seq, continuous, present ms)` around a gap; `None` present: never reported.
/// Returns the last line, which presented 508 ms in, right after the frame before it.
#[allow(clippy::type_complexity)]
fn after_gap(frames: &[(Option<u64>, bool, Option<Option<u64>>)]) -> rune_json::Value {
    let start = crate::time::now();
    let fake = Arc::new(Fake::default());
    let mut presents = Presents::new(fake.clone(), start);
    let mut out = Vec::new();
    presents.push(r#"{"t":0"#.into(), Some(100), true, &mut out);
    fake.0.lock().unwrap().push((100, Some(start)));
    for (k, &(seq, continuous, present)) in frames.iter().enumerate() {
        presents.push(format!(r#"{{"t":{}"#, k + 1), seq, continuous, &mut out);
        if let (Some(seq), Some(at)) = (seq, present) {
            fake.0.lock().unwrap().push((seq, at.map(|ms| start + Duration::from_millis(ms))));
        }
    }
    presents.push(r#"{"t":"last""#.into(), Some(200), true, &mut out);
    fake.0.lock().unwrap().push((200, Some(start + Duration::from_millis(508))));
    presents.flush(&mut out);
    let last = written(&out).pop().unwrap();
    assert_eq!((last["t"].as_str(), last["present_ms"].as_f64()), (Some("last"), Some(508.0)));
    last
}

#[test]
fn a_skipped_first_frame_after_idle_starts_no_interval() {
    let last = after_gap(&[(Some(1), false, Some(None))]);
    assert!(last.get("present_dt_ms").is_none(), "the idle gap is not cadence: {last}");
}

#[test]
fn a_frame_without_a_drawable_breaks_the_interval() {
    let last = after_gap(&[(None, true, None)]);
    assert!(last.get("present_dt_ms").is_none(), "{last}");
}

#[test]
fn a_present_that_never_came_breaks_the_interval() {
    let last = after_gap(&[(Some(1), true, None)]);
    assert!(last.get("present_dt_ms").is_none(), "{last}");
    // The interval still spans two presented frames drawn back to back.
    assert_eq!(after_gap(&[(Some(1), true, Some(Some(500)))])["present_dt_ms"].as_f64(), Some(8.0));
}

const HEADER: &str = r#"{"type":"header","launch":"rune","width":480,"height":120,"hz":120.0,"scale":2,"clock":"wall"}"#;

#[test]
fn summary_counts_bunched_and_missed_intervals_and_lag() {
    let mut trace = vec![HEADER.to_owned()];
    // target, present, interval
    let frames: [(f64, Option<f64>, Option<f64>); 7] = [
        (8.0, Some(25.0), None),
        (16.4, Some(33.3), Some(8.3)),
        (24.7, Some(33.8), Some(0.5)), // bunched
        (33.0, Some(34.6), Some(0.8)), // bunched
        (41.4, Some(58.3), Some(23.7)), // missed (> 12.5 ms)
        (49.7, None, None), // skipped
        (58.0, Some(66.7), Some(8.4)),
    ];
    for (k, (target, present, dt)) in frames.into_iter().enumerate() {
        let mut line = rune_json::json!({ "t": k, "n": 1, "target_ms": target });
        line["present_ms"] = present.into();
        if let Some(dt) = dt { line["present_dt_ms"] = dt.into(); }
        trace.push(line.to_string());
    }
    let s = Summary::of_trace(&trace.join("\n")).unwrap();
    assert_eq!((s.frames, s.presented, s.skipped, s.bunched, s.missed), (7, 6, 1, 2, 1));
    let i = s.interval.unwrap();
    assert_eq!((i.p50, i.p95, i.max), (8.3, 23.7, 23.7));
    let lag = s.lag.unwrap();
    assert!((lag.p50 - 9.1).abs() < 1e-9 && (lag.max - 17.0).abs() < 1e-9, "{lag:?}");
    assert!(s.to_string().contains("2 bunched (<2 ms), 1 missed (>12.50 ms)"), "{s}");
}

#[test]
fn traces_without_present_times_have_no_summary() {
    let old = [HEADER, r#"{"t":0,"n":1,"quality":{"cpu_ms":0.2}}"#, r#"{"t":8.33,"n":1,"e":[[1,0,0,10,10,1,0,0]]}"#].join("\n");
    assert_eq!(Summary::of_trace(&old), None);
    // A trace with targets but no present source (another platform) has none either.
    let targets = [HEADER, r#"{"t":0,"n":1,"target_ms":8.0}"#].join("\n");
    assert_eq!(Summary::of_trace(&targets), None);
    assert_eq!(Summary::of_trace(""), None);
}

#[test]
fn summary_uses_settled_frame_refresh_rate_over_initial_header() {
    let header = r#"{"type":"header","launch":"rune","width":480,"height":120,"hz":60.0000024000001,"scale":2,"clock":"wall"}"#;
    let trace = [
        header,
        r#"{"t":0,"n":1,"present_ms":16.0}"#,
        r#"{"t":8.3,"n":1,"hz":120,"present_ms":null}"#,
        r#"{"t":16.6,"n":1,"present_ms":24.33,"present_dt_ms":8.33}"#,
        r#"{"t":33.3,"n":1,"present_ms":41.0,"present_dt_ms":16.67}"#,
        r#"{"t":41.6,"n":1,"hz":0,"present_ms":49.33,"present_dt_ms":8.33}"#,
        r#"{"t":66.6,"n":1,"present_ms":74.83,"present_dt_ms":25.5}"#,
    ].join("\n");
    let s = Summary::of_trace(&trace).unwrap();
    assert_eq!((s.hz, s.frames, s.presented, s.skipped, s.missed), (120.0, 6, 5, 1, 2));
    assert!(s.to_string().contains("at 120 Hz") && s.to_string().contains("2 missed (>12.50 ms)"), "{s}");
}

#[test]
fn spread_uses_nearest_rank() {
    let s = Spread::of((1..=20).map(f64::from).collect()).unwrap();
    assert_eq!((s.p50, s.p95, s.max), (10.0, 19.0, 20.0));
    assert_eq!(Spread::of(vec![4.0]), Some(Spread { p50: 4.0, p95: 4.0, max: 4.0 }));
    assert_eq!(Spread::of(Vec::new()), None);
}

#[cfg(not(target_arch = "wasm32"))]
static HOOK_LOCK: Mutex<()> = Mutex::new(());

#[cfg(target_os = "macos")]
#[test]
#[allow(unsafe_code)]
fn kvo_observed_layer_hook_in_both_orders() {
    use std::ffi::CStr;

    use rune_objc::foundation::{NSKeyValueObservingOptions, NSObject};
    use rune_objc::runtime::{Class, class_getName, object_getClass};
    use rune_objc::{AnyObject, NSString, Retained, autoreleasepool};

    let _hook_lock = HOOK_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let isa_of = |obj: &NSObject| -> *const Class {
        // SAFETY: `obj` is a live `NSObject`; `object_getClass` reads the real `isa` pointer
        // rather than `-[NSObject class]`, which KVO (`NSKVONotifying_*`) overrides.
        unsafe { object_getClass(obj.as_objc_ptr()) }
    };
    let class_name = |cls: *const Class| -> &'static [u8] {
        // SAFETY: `cls` is a non-null registered Objective-C class returned by `object_getClass`.
        unsafe { CStr::from_ptr(class_getName(cls)).to_bytes() }
    };
    let to_any = |obj: &Retained<NSObject>| -> Retained<AnyObject> {
        // SAFETY: `NSObject` is an Objective-C object; `cast` preserves the `+1` retain count.
        unsafe { obj.clone().cast::<AnyObject>() }
    };

    autoreleasepool(|| {
        let key = NSString::from_str("probe");
        let observer = NSObject::new();

        // Order 1: LayerHook first, then KVO observes, hook drops, observer comes off, re-hook reuses class.
        let below = NSObject::new();
        let log = Arc::new(metal::Log::untraced());
        let hook =
            metal::LayerHook::hook_instance(to_any(&below), log.clone()).expect("hook plain object");
        let hooked_class = isa_of(&below);
        assert!(class_name(hooked_class).starts_with(b"RunePresentTimed_"));

        // SAFETY: live `NSObject` instances; observer is removed before either drops.
        unsafe {
            below.add_observer_for_key_path(
                observer.as_any_object(),
                &key,
                NSKeyValueObservingOptions::empty(),
                std::ptr::null_mut(),
            );
        }
        let kvo_class = isa_of(&below);
        assert!(class_name(kvo_class).starts_with(b"NSKVONotifying_"));

        drop(hook);
        assert!(
            std::ptr::eq(isa_of(&below), kvo_class),
            "dropping hook while KVO is on top leaves KVO intact"
        );
        // SAFETY: `observer` was registered on `below` for `key` immediately above.
        unsafe { below.remove_observer_for_key_path(observer.as_any_object(), &key) };

        // After KVO restores our leftover class, re-hooking reuses it rather than stacking a second one.
        let again =
            metal::LayerHook::hook_instance(to_any(&below), log).expect("re-hook leftover class");
        assert!(std::ptr::eq(isa_of(&below), hooked_class));
        drop(again);
        assert!(!class_name(isa_of(&below)).starts_with(b"RunePresentTimed_"));

        // Order 2: KVO observes first, then LayerHook skips it, then observer comes off.
        let above = NSObject::new();
        // SAFETY: live `NSObject` instances; observer is removed before either drops.
        unsafe {
            above.add_observer_for_key_path(
                observer.as_any_object(),
                &key,
                NSKeyValueObservingOptions::empty(),
                std::ptr::null_mut(),
            );
        }
        let kvo_class = isa_of(&above);
        assert!(class_name(kvo_class).starts_with(b"NSKVONotifying_"));

        let log = Arc::new(metal::Log::untraced());
        assert!(
            metal::LayerHook::hook_instance(to_any(&above), log).is_none(),
            "skip already KVO-observed object"
        );
        assert!(std::ptr::eq(isa_of(&above), kvo_class), "KVO's class must stay on top");
        // SAFETY: `observer` was registered on `above` for `key` immediately above.
        unsafe { above.remove_observer_for_key_path(observer.as_any_object(), &key) };
    });
}

#[test]
fn metal_presented_time_zero_maps_to_discarded_not_presented_none() {
    let now = crate::time::now();
    // Skipped Metal drawables report presentedTime == 0.0 (or non-positive / non-finite).
    assert_eq!(metal_presented_instant(now, 100.0, 0.0), None);
    assert_eq!(metal_presented_outcome(now, 100.0, 0.0), crate::PresentedOutcome::Discarded);
    assert_eq!(metal_presented_outcome(now, 100.0, -1.0), crate::PresentedOutcome::Discarded);
    assert_eq!(metal_presented_outcome(now, 100.0, f64::NAN), crate::PresentedOutcome::Discarded);
    assert_eq!(metal_drawable_outcome(None), crate::PresentedOutcome::Discarded);

    // Positive presentedTime maps onto Presented(Some(instant)).
    let expected = now + Duration::from_millis(8);
    assert_eq!(metal_presented_instant(now, 100.0, 100.008), Some(expected));
    assert_eq!(
        metal_presented_outcome(now, 100.0, 100.008),
        crate::PresentedOutcome::Presented(Some(expected))
    );
    assert_eq!(
        metal_drawable_outcome(Some(expected)),
        crate::PresentedOutcome::Presented(Some(expected))
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn metal_log_records_first_on_display_without_present_hook() {
    let _marks = crate::marks::test_scope();
    // Untraced log with no App::on_frame_presented hook registered (`traced = false`, `callbacks = false`).
    let log = metal_log::Log::untraced();
    let now = crate::time::now();
    let find_mark = || {
        crate::marks::marks()
            .into_iter()
            .find(|(name, _)| *name == "frame.first.on_display")
            .map(|(_, at)| at)
    };

    assert!(!crate::marks::on_display_recorded());
    assert_eq!(find_mark(), None);

    // Skipped pre-order-in drawable (presentedTime == 0.0) must NOT stamp frame.first.on_display.
    assert!(!log.record_presented_with(1, 0.0, || (now, 100.0)));
    assert_eq!(log.on_screen(), 0);
    assert_eq!(log.skipped(), 1);
    assert!(!crate::marks::on_display_recorded());
    assert_eq!(find_mark(), None);

    // First displayed drawable stamps frame.first.on_display even without a present hook.
    let expected = now - Duration::from_millis(4);
    assert!(!log.record_presented_with(2, 99.996, || (now, 100.0)));
    assert_eq!(log.on_screen(), 2);
    assert!(crate::marks::on_display_recorded());
    assert_eq!(find_mark(), Some(expected));

    // Subsequent displayed drawables advance on_screen without overwriting frame.first.on_display.
    assert!(!log.record_presented_with(3, 100.012, || (now, 100.0)));
    assert_eq!(log.on_screen(), 3);
    assert_eq!(find_mark(), Some(expected));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn metal_log_tracks_skipped_drawables_and_watch_skip_wake() {
    let _marks = crate::marks::test_scope();
    let log = metal_log::Log::untraced();
    let now = crate::time::now();

    assert!(!log.record_presented_with(1, 0.0, || (now, 50.0)));
    assert_eq!(log.skipped(), 1);

    log.watch_skip(true);
    assert!(
        log.record_presented_with(2, 0.0, || (now, 50.0)),
        "skipped drawable wakes the main loop while launch watch_skip is armed"
    );
    assert_eq!(log.skipped(), 2);

    log.watch_skip(false);
    assert!(!log.record_presented_with(3, 0.0, || (now, 50.0)));
    assert_eq!(log.skipped(), 3);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn metal_log_after_presented_active_records_and_clears_without_present_hook() {
    let _marks = crate::marks::test_scope();
    let log = metal_log::Log::untraced();
    let now = crate::time::now();

    // Inactive by default: records nothing into callback buffer.
    assert!(!log.callback_watching());
    assert!(!log.record_presented_with(1, 0.0, || (now, 200.0)));
    let mut out = Vec::new();
    log.poll_and_watch_with(&mut out, false, || (now, 200.0));
    assert!(out.is_empty());

    // Activating for one-shot Tx::after_presented buffers both skipped and displayed drawables and wakes.
    log.set_after_presented_active(true);
    assert!(log.callback_watching());
    assert!(log.record_presented_with(2, 0.0, || (now, 200.0)));
    assert!(log.record_presented_with(3, 200.010, || (now, 200.0)));
    log.poll_and_watch_with(&mut out, true, || (now, 200.0));
    let outcomes: Vec<_> = out
        .drain(..)
        .map(|(seq, at)| (seq, metal_drawable_outcome(at)))
        .collect();
    assert_eq!(
        outcomes,
        vec![
            (2, crate::PresentedOutcome::Discarded),
            (3, crate::PresentedOutcome::Presented(Some(now + Duration::from_millis(10)))),
        ]
    );

    // Deactivating clears watch and stops buffering so idle windows never wake.
    log.set_after_presented_active(false);
    assert!(!log.callback_watching());
    assert!(!log.record_presented_with(4, 200.020, || (now, 200.0)));
    log.poll_and_watch_with(&mut out, false, || (now, 200.0));
    assert!(out.is_empty());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn metal_log_set_after_presented_inactive_preserves_unread_entries_until_drained_or_cleared() {
    let _marks = crate::marks::test_scope();
    let log = metal_log::Log::untraced();
    let now = crate::time::now();

    log.set_after_presented_active(true);
    assert!(log.record_presented_with(1, 200.010, || (now, 200.0)));
    assert!(log.record_presented_with(2, 200.020, || (now, 200.0)));

    // Partial drain leaves seq 2 buffered for a not-yet-registered frame.
    let mut out = Vec::new();
    log.poll_and_watch_up_to_with(&mut out, true, 1, || (now, 200.0));
    assert_eq!(out, vec![(1, Some(now + Duration::from_millis(10)))]);
    out.clear();

    // Deactivating turns watch and future buffering off immediately (so unrelated completions
    // cannot keep waking the main loop) while preserving the already-buffered unread seq 2.
    log.set_after_presented_active(false);
    assert!(!log.callback_watching());
    assert!(!log.record_presented_with(3, 200.030, || (now, 200.0)));

    // The preserved unread seq 2 is still readable on the next poll, while seq 3 was ignored.
    log.poll_and_watch_up_to_with(&mut out, false, 3, || (now, 200.0));
    assert_eq!(out, vec![(2, Some(now + Duration::from_millis(20)))]);
    out.clear();
    assert!(!log.callback_watching());
    assert!(!log.record_presented_with(4, 200.040, || (now, 200.0)));

    // Explicit teardown clear discards unread entries and disables temporary buffering.
    log.set_after_presented_active(true);
    assert!(log.record_presented_with(5, 200.050, || (now, 200.0)));
    log.clear_callbacks();
    assert!(!log.callback_watching());
    assert!(!log.record_presented_with(6, 200.060, || (now, 200.0)));
    log.poll_and_watch_with(&mut out, false, || (now, 200.0));
    assert!(out.is_empty());

    // Permanent callback logs (`App::on_frame_presented`) ignore `clear_callbacks`.
    let permanent = metal_log::Log::new(false, true);
    assert!(!permanent.record_presented_with(1, 200.010, || (now, 200.0)));
    permanent.clear_callbacks();
    permanent.poll_and_watch_with(&mut out, false, || (now, 200.0));
    assert_eq!(out, vec![(1, Some(now + Duration::from_millis(10)))]);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn metal_log_zero_present_time_advances_landed_and_wakes_shadow_without_polluting_timing() {
    let _marks = crate::marks::test_scope();
    let log = metal_log::Log::new(false, true);
    let now = crate::time::now();

    // Shadow watch armed: a zero presentedTime still advances `landed` and wakes the main loop
    // without advancing `on_screen`, stamping `frame.first.on_display`, or inventing a timestamp
    // in pacing/callback telemetry.
    log.watch(true);
    assert!(
        log.record_presented_with(1, 0.0, || (now, 100.0)),
        "zero presentedTime must wake shadow watch"
    );
    assert_eq!(log.landed(), 1);
    assert_eq!(log.skipped(), 1);
    assert_eq!(log.on_screen(), 0);
    assert!(!crate::marks::on_display_recorded());

    let mut pacing = Vec::new();
    log.poll_pacing_with(|seq, at| pacing.push((seq, at)), || (now, 100.0));
    assert_eq!(pacing, vec![(1, None)]);

    let mut cb = Vec::new();
    log.poll_and_watch_with(&mut cb, false, || (now, 100.0));
    assert_eq!(cb, vec![(1, None)]);

    // A normal positive presentedTime advances both `on_screen` and `landed` and reports a real instant.
    assert!(log.record_presented_with(2, 100.012, || (now, 100.0)));
    assert_eq!(log.landed(), 2);
    assert_eq!(log.on_screen(), 2);
    assert!(crate::marks::on_display_recorded());

    pacing.clear();
    log.poll_pacing_with(|seq, at| pacing.push((seq, at)), || (now, 100.0));
    assert_eq!(pacing, vec![(2, Some(now + Duration::from_millis(12)))]);

    log.watch(false);
    assert!(!log.record_presented_with(3, 0.0, || (now, 100.0)));
    assert_eq!(log.landed(), 3);
    assert_eq!(log.on_screen(), 2);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn metal_log_tracks_scanout_cadence_and_gated_completed_present_times() {
    let _marks = crate::marks::test_scope();
    let log = metal_log::Log::untraced();
    log.set_expected_period(Duration::from_millis(16));
    let now = crate::time::now();

    // Gate off: monotonic scanout counters update, but observation ring stays silent.
    log.record_obs_submitted(1, 10, Some(now + Duration::from_millis(10)));
    assert!(!log.record_presented_with(1, 100.010, || (now, 100.0)));
    let mut delivered = Vec::new();
    log.drain_obs_presented(|pt| delivered.push(pt));
    assert!(delivered.is_empty());

    // Enable gated observation: correlate drawable seqs to frame seqs and compute dt + target lag.
    log.set_obs_active(true);
    let target2 = now + Duration::from_millis(26);
    let target3 = now + Duration::from_millis(42);
    let target4 = now + Duration::from_millis(58);
    log.record_obs_submitted(2, 20, Some(target2));
    log.record_obs_submitted(3, 21, Some(target3));
    log.record_obs_submitted(4, 22, Some(target4));
    log.record_obs_submitted(5, 23, None);

    // Drawable 2 lands 1 ms late (dt = 17 ms from drawable 1 -> normal).
    assert!(!log.record_presented_with(2, 100.027, || (now, 100.0)));
    // Drawable 3 bunches 1 ms after drawable 2 (< 2 ms -> bunched_under_2ms).
    assert!(!log.record_presented_with(3, 100.028, || (now, 100.0)));
    // Drawable 4 lands 32 ms after drawable 3 (> 1.5 * 16 ms = 24 ms -> missed_over_1p5x).
    assert!(!log.record_presented_with(4, 100.060, || (now, 100.0)));
    // Drawable 5 skipped by Metal (presentedTime == 0.0 -> metal_skipped_drawables).
    assert!(!log.record_presented_with(5, 0.0, || (now, 100.0)));

    log.drain_obs_presented(|pt| delivered.push(pt));
    assert_eq!(delivered.len(), 3);
    assert_eq!(delivered[0].seq, 20);
    assert_eq!(delivered[0].present_dt_us, None);
    assert_eq!(delivered[0].target_lag_us, Some(1_000));
    assert_eq!(delivered[1].seq, 21);
    assert_eq!(delivered[1].present_dt_us, Some(1_000));
    assert_eq!(delivered[1].target_lag_us, Some(-14_000));
    assert_eq!(delivered[2].seq, 22);
    assert_eq!(delivered[2].present_dt_us, Some(32_000));
    assert_eq!(delivered[2].target_lag_us, Some(2_000));

    // Early completion arriving before record_obs_submitted is retained and delivered once registered.
    assert!(!log.record_presented_with(6, 100.076, || (now, 100.0)));
    delivered.clear();
    log.drain_obs_presented(|pt| delivered.push(pt));
    assert!(delivered.is_empty(), "early completion must wait for registration");
    log.record_obs_submitted(6, 24, Some(now + Duration::from_millis(75)));
    log.drain_obs_presented(|pt| delivered.push(pt));
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].seq, 24);
    assert_eq!(delivered[0].target_lag_us, Some(1_000));

    let sc = log.scanout_snapshot();
    assert_eq!(sc.presented, 5);
    assert_eq!(sc.bunched_under_2ms, 1);
    assert_eq!(sc.missed_over_1p5x, 1);
    assert_eq!(sc.metal_skipped_drawables, 1);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn metal_log_poll_up_to_retains_unregistered_completions_for_next_drain() {
    let _marks = crate::marks::test_scope();
    let log = metal_log::Log::new(false, true);
    let now = crate::time::now();

    // Interleaved worker completions (including an out-of-order seq 3 arriving before seq 1 and 2).
    assert!(!log.record_presented_with(3, 100.375, || (now, 100.0)));
    assert!(!log.record_presented_with(1, 100.125, || (now, 100.0)));
    assert!(!log.record_presented_with(2, 100.250, || (now, 100.0)));

    // Below all buffered seqs: nothing drained, clock not called, watch flag still updated.
    let mut out = Vec::new();
    let mut clock_calls = 0usize;
    log.poll_and_watch_up_to_with(&mut out, true, 0, || {
        clock_calls += 1;
        (now, 100.0)
    });
    assert!(out.is_empty());
    assert_eq!(clock_calls, 0);
    assert!(log.callback_watching());

    // Drain up to registered seq 1: keeps 2 and 3 buffered for later passes.
    log.poll_and_watch_up_to_with(&mut out, true, 1, || (now, 100.0));
    assert_eq!(out, vec![(1, Some(now + Duration::from_millis(125)))]);
    out.clear();

    // Register seq 2 and drain: keeps 3 buffered.
    log.poll_and_watch_up_to_with(&mut out, true, 2, || (now, 100.0));
    assert_eq!(out, vec![(2, Some(now + Duration::from_millis(250)))]);
    out.clear();

    // Register seq 3 and drain with watch=false: delivers 3 and clears watch.
    log.poll_and_watch_up_to_with(&mut out, false, 3, || (now, 100.0));
    assert_eq!(out, vec![(3, Some(now + Duration::from_millis(375)))]);
    assert!(!log.callback_watching());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn metal_log_gates_presented_handler_and_tracks_active_count() {
    let _hook_lock = HOOK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _marks = crate::marks::test_scope();
    let base = metal_log::active_handlers();
    let now = crate::time::now();
    let log = metal_log::Log::untraced();

    // Unhooked logs start armed (until first display) without incrementing `active_handlers`.
    assert!(log.needs_handler());
    assert!(!log.has_temporary_callbacks());
    assert_eq!(metal_log::active_handlers(), base);

    // Attaching a hook counts the armed log; a skipped launch frame keeps it armed.
    log.attach_hook();
    assert_eq!(metal_log::active_handlers(), base + 1);
    assert!(!log.record_presented_with(1, 0.0, || (now, 100.0)));
    assert!(log.needs_handler());
    assert_eq!(metal_log::active_handlers(), base + 1);

    // First displayed drawable disarms the log and clears its active-handler count.
    assert!(!log.record_presented_with(2, 100.016, || (now, 100.0)));
    assert!(!log.needs_handler());
    assert_eq!(metal_log::active_handlers(), base);

    // Each consumer flag keeps the handler armed until every active flag clears.
    log.set_obs_active(true);
    assert!(log.needs_handler());
    assert_eq!(metal_log::active_handlers(), base + 1);
    log.watch(true);
    log.set_obs_active(false);
    assert!(log.needs_handler());
    log.watch(false);
    assert!(!log.needs_handler());
    assert_eq!(metal_log::active_handlers(), base);

    log.watch_skip(true);
    assert!(log.needs_handler());
    log.watch_skip(false);
    assert!(!log.needs_handler());

    log.set_after_presented_active(true);
    assert!(log.has_temporary_callbacks());
    assert!(log.needs_handler());
    log.set_after_presented_active(false);
    assert!(!log.has_temporary_callbacks());
    assert!(!log.needs_handler());

    log.set_after_presented_active(true);
    log.clear_callbacks();
    assert!(!log.has_temporary_callbacks());
    assert!(!log.needs_handler());

    // Sustained FIFO burst detection follows `PresentDrain`'s 7/4 * hw_period threshold.
    let p60 = Duration::from_nanos(16_666_666);
    let t0 = now + Duration::from_millis(10);
    log.note_fifo_acquire(Some(t0), Some(p60));
    assert!(!log.needs_handler(), "first tick after idle is not a burst");
    log.note_fifo_acquire(Some(t0), Some(p60));
    assert!(!log.needs_handler(), "same-target reacquire preserves sparse state");
    let t30 = t0 + Duration::from_nanos(33_333_333);
    log.note_fifo_acquire(Some(t30), Some(p60));
    assert!(!log.needs_handler(), "30 Hz ambient stays below 60 Hz burst rate");
    let t_edge = t30 + Duration::from_nanos(29_166_665);
    log.note_fifo_acquire(Some(t_edge), Some(p60));
    assert!(!log.needs_handler(), "exact 7/4 * hw_period counts as a natural gap");
    let t_burst = t_edge + p60;
    log.note_fifo_acquire(Some(t_burst), Some(p60));
    assert!(log.needs_handler(), "consecutive 60 Hz tick arms burst handler");
    log.note_fifo_acquire(Some(t_burst), Some(p60));
    assert!(log.needs_handler(), "same-target reacquire preserves burst state");
    log.note_fifo_acquire(Some(t_burst + Duration::from_millis(40)), Some(p60));
    assert!(!log.needs_handler(), "gap disarms burst handler");

    let p120 = Duration::from_nanos(8_333_333);
    let t_hi = t_burst + Duration::from_millis(100);
    log.note_fifo_acquire(Some(t_hi), Some(p120));
    log.note_fifo_acquire(Some(t_hi + p60), Some(p120));
    assert!(!log.needs_handler(), "60 Hz step on 120 Hz display is a natural gap");
    log.note_fifo_acquire(Some(t_hi + p60 + p120), Some(p120));
    assert!(log.needs_handler(), "consecutive 120 Hz tick arms burst handler");
    log.clear_pacing();
    assert!(!log.needs_handler(), "clear_pacing disarms burst handler");

    // Overlapping hooks on one log (e.g. surface replacement) stay balanced.
    log.attach_hook();
    assert_eq!(metal_log::active_handlers(), base);
    log.watch(true);
    assert_eq!(metal_log::active_handlers(), base + 2);
    log.detach_hook();
    assert_eq!(metal_log::active_handlers(), base + 1);
    log.watch(false);
    assert_eq!(metal_log::active_handlers(), base);
    log.detach_hook();
    assert_eq!(metal_log::active_handlers(), base);

    // Permanent traced and callback logs remain armed after first display.
    let traced = metal_log::Log::new(true, false);
    assert!(!traced.record_presented_with(1, 100.016, || (now, 100.0)));
    assert!(traced.needs_handler());

    let permanent = metal_log::Log::new(false, true);
    assert!(!permanent.record_presented_with(1, 100.016, || (now, 100.0)));
    permanent.set_after_presented_active(false);
    permanent.clear_callbacks();
    assert!(!permanent.has_temporary_callbacks());
    assert!(permanent.needs_handler());
}

#[cfg(target_os = "macos")]
#[test]
fn metal_wake_main_signals_shared_source_from_any_thread() {
    super::metal::wake_main();
    std::thread::spawn(super::metal::wake_main)
        .join()
        .expect("wake_main from worker thread must not panic");
}
