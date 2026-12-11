//! Timer wake scheduling, keyed wake replacement/cancellation, and zero-drift no-op re-requests.

use std::time::Duration;

use crate::{Cx, El, Env, ManualClock, Runtime, Tx, WakeKey};

fn view(_: &(), _: &mut Cx<()>) -> El { crate::el() }

fn view_state<S>(_: &S, _: &mut Cx<S>) -> El { crate::el() }

fn install_manual_clock<S>(rt: &mut Runtime<S>) {
    rt.wall_start = Some(crate::time::now());
    rt.frame.set_test_clock(ManualClock::new(60.0));
}

fn advance_manual_clock<S>(rt: &mut Runtime<S>, secs: f64) {
    let clock = rt.frame.test_clock_mut().expect("test clock installed");
    clock.seek(clock.now() + secs);
}

#[test]
fn an_unreachable_deadline_never_arms_a_wake() {
    let mut rt = Runtime::new((), view, (100.0, 100.0), Env::default());
    rt.core_mut().wake_at(f64::INFINITY);
    assert_eq!(rt.wake_deadline(), None, "an infinite deadline never wakes");
    rt.core_mut().wake_at(f64::MAX);
    assert_eq!(rt.wake_deadline(), Some(31_536_000.0), "a deadline past Duration's range waits a year");
    rt.core_mut().wake_at(1.5);
    assert_eq!(rt.wake_deadline(), Some(1.5), "reachable deadlines still arm");
}

#[test]
fn wake_at_key_then_cancel_disarms_and_skips_timer_poll() {
    const K: WakeKey = WakeKey::new(1);

    let mut rt = Runtime::new(Vec::<f64>::new(), view_state, (100.0, 100.0), Env::default());
    rt.poll = Some(|seen, clock, _tx| {
        seen.push(clock);
        false
    });
    rt.frame(0.0);
    rt.state.clear();

    // Arm at 5.0, then cancel before it fires and flush pending wakes.
    rt.update(|_, tx| tx.wake_at_key(K, 5.0));
    rt.schedule_pending_wakes();
    assert_eq!(rt.wake_deadline(), Some(5.0));

    rt.update(|_, tx| tx.cancel_wake(K));
    rt.schedule_pending_wakes();
    assert_eq!(rt.wake_deadline(), None, "cancelled wake clears deadline");
    assert!(!rt.core().has_pending_wakes());

    // A coarse step past 5.0 runs no intermediate timer poll at 5.0 (only the explicit frame at 6.0).
    rt.frame(6.0);
    assert_eq!(rt.state, [6.0], "cancelled wake must not fire at 5.0");
    assert_eq!(rt.wake_deadline(), None);

    // Cancelling via `update` immediately before a coarse `frame` (without `schedule_pending_wakes`)
    // also skips the superseded 11.0 timer sub-step.
    rt.state.clear();
    rt.update(|_, tx| tx.wake_at_key(K, 11.0));
    rt.schedule_pending_wakes();
    assert_eq!(rt.wake_deadline(), Some(11.0));
    rt.update(|_, tx| tx.cancel_wake(K));
    rt.frame(6.0);
    assert_eq!(rt.state, [12.0], "pending cancel suppresses stale timer sub-step");
    assert_eq!(rt.wake_deadline(), None);
}

#[test]
fn cancelling_one_of_two_keyed_wakes_preserves_the_other() {
    const EARLY: WakeKey = WakeKey::new(1);
    const LATE: WakeKey = WakeKey::new(2);

    // Cancel the later wake: the earlier still fires.
    let mut rt = Runtime::new(Vec::<f64>::new(), view_state, (100.0, 100.0), Env::default());
    rt.poll = Some(|seen, clock, _tx| {
        seen.push(clock);
        false
    });
    rt.frame(0.0);
    rt.state.clear();

    rt.update(|_, tx| {
        tx.wake_at_key(EARLY, 3.0);
        tx.wake_at_key(LATE, 7.0);
    });
    rt.schedule_pending_wakes();
    assert_eq!(rt.wake_deadline(), Some(3.0));

    rt.update(|_, tx| tx.cancel_wake(LATE));
    rt.schedule_pending_wakes();
    assert_eq!(rt.wake_deadline(), Some(3.0));
    rt.frame(8.0);
    assert_eq!(rt.state, [3.0, 8.0], "earlier wake fires at 3.0; cancelled 7.0 wake does not");
    assert_eq!(rt.wake_deadline(), None);

    // Cancel the earlier wake: deadline moves forward to the later one.
    rt.state.clear();
    rt.update(|_, tx| {
        tx.wake_at_key(EARLY, 10.0);
        tx.wake_at_key(LATE, 14.0);
    });
    rt.schedule_pending_wakes();
    assert_eq!(rt.wake_deadline(), Some(10.0));
    rt.update(|_, tx| tx.cancel_wake(EARLY));
    rt.schedule_pending_wakes();
    assert_eq!(rt.wake_deadline(), Some(14.0));
    rt.frame(8.0);
    assert_eq!(rt.state, [14.0, 16.0], "later wake still fires at 14.0");
    assert_eq!(rt.wake_deadline(), None);
}

#[test]
fn cancelling_shared_deadline_preserves_other_keys_and_unkeyed_wakes() {
    const K1: WakeKey = WakeKey::new(10);
    const K2: WakeKey = WakeKey::new(20);

    let mut rt = Runtime::new((), view, (100.0, 100.0), Env::default());
    rt.frame(0.0);

    // Two keys sharing 5.0 plus an unkeyed wake at 5.0.
    rt.update(|_, tx| {
        tx.wake_at(5.0);
        tx.wake_at_key(K1, 5.0);
        tx.wake_at_key(K2, 5.0);
    });
    rt.schedule_pending_wakes();
    assert_eq!(rt.wake_deadline(), Some(5.0));

    rt.update(|_, tx| tx.cancel_wake(K1));
    rt.schedule_pending_wakes();
    assert_eq!(rt.wake_deadline(), Some(5.0));
    assert_eq!(rt.core().frame.keyed_wakes().len(), 1);
    assert_eq!(rt.core().frame.keyed_wakes()[0].key, K2);

    rt.update(|_, tx| tx.cancel_wake(K2));
    rt.schedule_pending_wakes();
    assert!(rt.core().frame.keyed_wakes().is_empty());
    assert_eq!(rt.wake_deadline(), Some(5.0), "unkeyed wake at 5.0 remains armed");

    // Advance past 5.0 to drain the unkeyed wake.
    rt.frame(5.0);
    assert_eq!(rt.wake_deadline(), None);
}

#[test]
fn cancelling_unknown_or_already_fired_key_is_a_noop() {
    const K: WakeKey = WakeKey::new(99);

    let mut rt = Runtime::new((), view, (100.0, 100.0), Env::default());
    rt.frame(0.0);

    rt.update(|_, tx| tx.cancel_wake(K));
    assert!(!rt.core().has_pending_wakes(), "pending cancel alone does not claim an active wake");
    rt.schedule_pending_wakes();
    assert_eq!(rt.wake_deadline(), None);
    assert_eq!(rt.core().frame.keyed_wake_mutations(), 0);

    // Arm, let it fire, then cancel the spent key.
    rt.update(|_, tx| tx.wake_at_key(K, 2.0));
    rt.schedule_pending_wakes();
    assert_eq!(rt.wake_deadline(), Some(2.0));
    rt.frame(3.0);
    assert_eq!(rt.wake_deadline(), None);

    let mutations_after_fire = rt.core().frame.keyed_wake_mutations();
    rt.update(|_, tx| tx.cancel_wake(K));
    rt.schedule_pending_wakes();
    assert_eq!(rt.wake_deadline(), None);
    assert_eq!(rt.core().frame.keyed_wake_mutations(), mutations_after_fire);
}

#[test]
fn wake_at_key_replaces_deadline_without_accumulating_or_reallocating() {
    const A: WakeKey = WakeKey::new(1);
    const B: WakeKey = WakeKey::new(2);
    const C: WakeKey = WakeKey::new(3);

    let mut rt = Runtime::new(Vec::<f64>::new(), view_state, (100.0, 100.0), Env::default());
    rt.poll = Some(|seen, clock, _tx| {
        seen.push(clock);
        false
    });
    rt.frame(0.0);
    rt.state.clear();

    // Move a single key later (5.0 -> 9.0) and verify coarse frame(6.0) skips stale 5.0.
    rt.update(|_, tx| tx.wake_at_key(A, 5.0));
    rt.schedule_pending_wakes();
    assert_eq!(rt.wake_deadline(), Some(5.0));

    rt.update(|_, tx| tx.wake_at_key(A, 9.0));
    rt.frame(6.0);
    assert_eq!(rt.state, [6.0], "replaced 5.0 deadline must not fire");
    assert_eq!(rt.wake_deadline(), Some(9.0));
    assert_eq!(rt.core().frame.keyed_wakes().len(), 1);

    // Add two more keys and verify in-place and reordering updates keep capacity constant.
    rt.update(|_, tx| {
        tx.wake_at_key(B, 12.0);
        tx.wake_at_key(C, 15.0);
    });
    rt.schedule_pending_wakes();
    let cap = rt.core().frame.keyed_wakes_capacity();
    assert_eq!(rt.core().frame.keyed_wakes().len(), 3);

    // Move middle within neighbors (12.0 -> 13.0), then to front (13.0 -> 7.0), then to back (7.0 -> 20.0).
    for (due, expected) in [
        (13.0, [(A, 9.0), (B, 13.0), (C, 15.0)]),
        (7.0, [(B, 7.0), (A, 9.0), (C, 15.0)]),
        (20.0, [(A, 9.0), (C, 15.0), (B, 20.0)]),
    ] {
        rt.update(|_, tx| tx.wake_at_key(B, due));
        rt.schedule_pending_wakes();
        let got: Vec<_> = rt.core().frame.keyed_wakes().iter().map(|e| (e.key, e.deadline)).collect();
        assert_eq!(got, expected);
        assert_eq!(rt.core().frame.keyed_wakes_capacity(), cap, "updating existing key must not reallocate");
    }
    assert_eq!(rt.wake_deadline(), Some(9.0));
}

#[test]
fn rerequesting_same_key_and_instant_across_frames_is_a_noop() {
    const RELATIVE_TIME: WakeKey = WakeKey::new(7);
    const TARGET: f64 = 5.0;

    let mut rt = Runtime::new(0u32, view_state, (100.0, 100.0), Env::default());
    rt.poll = Some(|polls, _clock, tx| {
        *polls += 1;
        tx.wake_at_key(RELATIVE_TIME, TARGET);
        false
    });
    install_manual_clock(&mut rt);

    // First frame arms the key at TARGET.
    rt.frame(0.0);
    assert_eq!(rt.wake_deadline().map(f64::to_bits), Some(TARGET.to_bits()));
    let initial_host_wake = crate::window::wall_wake_deadline(&rt).expect("host wake armed");
    let mutations_after_arm = rt.core().frame.keyed_wake_mutations();
    let cap_after_arm = rt.core().frame.keyed_wakes_capacity();
    assert_eq!(mutations_after_arm, 1);

    // Simulate 120 animated frames advancing by 1/60s (non-dyadic f64 increments where relative
    // `(due - clock) + now` round-tripping would drift). Each poll asks for the same `(key, due)`.
    for frame in 0..120 {
        advance_manual_clock(&mut rt, 1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(
            rt.wake_deadline().map(f64::to_bits),
            Some(TARGET.to_bits()),
            "frame {frame}: logical deadline must stay bit-identical without float drift",
        );
        assert_eq!(
            crate::window::wall_wake_deadline(&rt),
            Some(initial_host_wake),
            "frame {frame}: host wake deadline must not change",
        );
        assert_eq!(
            rt.core().frame.keyed_wake_mutations(),
            mutations_after_arm,
            "frame {frame}: identical (key, due) must be a no-op with no re-sort or mutation",
        );
        assert_eq!(rt.core().frame.keyed_wakes().len(), 1);
        assert_eq!(rt.core().frame.keyed_wakes_capacity(), cap_after_arm);
    }
    assert_eq!(rt.state, 121);
}

#[test]
fn wake_after_key_debounces_without_accumulating_stale_deadlines() {
    const DEBOUNCE: WakeKey = WakeKey::new(3);

    struct State {
        keep_arming: bool,
        polls: Vec<f64>,
    }

    let mut rt = Runtime::new(
        State { keep_arming: true, polls: Vec::new() },
        view_state,
        (100.0, 100.0),
        Env::default(),
    );
    rt.poll = Some(|s, clock, tx| {
        s.polls.push(clock);
        if s.keep_arming {
            tx.wake_after_key(DEBOUNCE, Duration::from_secs(1));
        }
        false
    });

    rt.frame(0.0);
    let cap = rt.core().frame.keyed_wakes_capacity();
    for _ in 0..20 {
        rt.frame(0.1);
        assert_eq!(rt.core().frame.keyed_wakes().len(), 1, "debounce must not accumulate stale deadlines");
        assert_eq!(rt.core().frame.keyed_wakes_capacity(), cap);
        let due = rt.wake_deadline().expect("armed");
        assert!((due - (rt.clock + 1.0)).abs() < 1e-12);
    }

    // Stop re-arming: the single remaining deadline fires once and clears.
    let expected_due = rt.wake_deadline().expect("armed");
    rt.state.keep_arming = false;
    rt.state.polls.clear();
    rt.frame(2.0);
    assert_eq!(rt.state.polls.len(), 2, "fires once at debounced deadline plus final frame");
    assert!((rt.state.polls[0] - expected_due).abs() < 1e-12);
    assert_eq!(rt.wake_deadline(), None);
}

#[test]
fn non_finite_wake_at_key_cancels_existing_and_extremes_normalize() {
    const K: WakeKey = WakeKey::new(5);

    let mut rt = Runtime::new((), view, (100.0, 100.0), Env::default());
    rt.frame(0.0);

    for bad in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
        rt.update(|_, tx| tx.wake_at_key(K, 5.0));
        rt.schedule_pending_wakes();
        assert_eq!(rt.wake_deadline(), Some(5.0));

        rt.update(|_, tx| tx.wake_at_key(K, bad));
        rt.schedule_pending_wakes();
        assert_eq!(rt.wake_deadline(), None, "non-finite {bad:?} cancels armed key");
        assert!(rt.core().frame.keyed_wakes().is_empty());
    }

    // Finite past Duration's range clamps to clock + 1 year.
    rt.update(|_, tx| tx.wake_at_key(K, f64::MAX));
    rt.schedule_pending_wakes();
    assert_eq!(rt.wake_deadline(), Some(31_536_000.0));

    // Duration::MAX via wake_after_key also clamps safely without panicking.
    rt.update(|_, tx| tx.wake_after_key(K, Duration::MAX));
    rt.schedule_pending_wakes();
    assert_eq!(rt.wake_deadline(), Some(31_536_000.0));

    // Negative and -0.0 normalize to +0.0, and repeating with +0.0 is a zero-mutation no-op.
    rt.update(|_, tx| tx.wake_at_key(K, -0.0));
    rt.schedule_pending_wakes();
    assert_eq!(rt.wake_deadline().map(f64::to_bits), Some(0.0_f64.to_bits()));
    let mutations = rt.core().frame.keyed_wake_mutations();
    rt.update(|_, tx| tx.wake_at_key(K, 0.0));
    rt.schedule_pending_wakes();
    assert_eq!(rt.core().frame.keyed_wake_mutations(), mutations);
}

#[test]
fn same_turn_and_merged_update_ordering_is_last_call_wins() {
    const K: WakeKey = WakeKey::new(11);

    let mut rt = Runtime::new((), view, (100.0, 100.0), Env::default());
    rt.frame(0.0);

    // Pre-arm at 3.0.
    rt.update(|_, tx| tx.wake_at_key(K, 3.0));
    rt.schedule_pending_wakes();
    assert_eq!(rt.wake_deadline(), Some(3.0));

    // Same Tx: wake_at_key then cancel_wake disarms.
    rt.update(|_, tx| {
        tx.wake_at_key(K, 5.0);
        tx.cancel_wake(K);
    });
    rt.schedule_pending_wakes();
    assert_eq!(rt.wake_deadline(), None);

    // Same Tx: cancel_wake then wake_at_key arms the new deadline.
    rt.update(|_, tx| {
        tx.cancel_wake(K);
        tx.wake_at_key(K, 9.0);
    });
    rt.schedule_pending_wakes();
    assert_eq!(rt.wake_deadline(), Some(9.0));

    // Separate merged updates before scheduling: last update wins in both orders.
    rt.update(|_, tx| tx.wake_at_key(K, 4.0));
    rt.update(|_, tx| tx.cancel_wake(K));
    rt.schedule_pending_wakes();
    assert_eq!(rt.wake_deadline(), None);

    rt.update(|_, tx| tx.cancel_wake(K));
    rt.update(|_, tx| tx.wake_at_key(K, 8.0));
    rt.schedule_pending_wakes();
    assert_eq!(rt.wake_deadline(), Some(8.0));
}

#[test]
fn resting_wake_and_hidden_poll_handle_keyed_wakes_and_cancellations() {
    const K1: WakeKey = WakeKey::new(1);
    const K2: WakeKey = WakeKey::new(2);

    #[derive(Clone, Copy)]
    enum Mode {
        StepKeyed,
        StepThenCancel,
        CancelK2,
        Idle,
    }

    let mut rt = Runtime::new(Mode::Idle, view_state, (100.0, 100.0), Env::default());
    rt.poll = Some(|mode, _clock, tx| {
        match *mode {
            Mode::StepKeyed => tx.wake_after_key(K1, Duration::ZERO),
            Mode::StepThenCancel => {
                tx.wake_after_key(K1, Duration::ZERO);
                tx.cancel_wake(K1);
            }
            Mode::CancelK2 => tx.cancel_wake(K2),
            Mode::Idle => {}
        }
        false
    });
    install_manual_clock(&mut rt);
    rt.frame(0.0);
    rt.frame(crate::frame::clock::RESUME_STEP);
    assert!(!rt.animating && rt.rests());

    // Arm K1 at 2.0 and K2 at 10.0 without marking the view dirty; resting wake at 2.0 cancels K2
    // without asking for a frame.
    assert!(!rt.update_if(|_, tx| {
        tx.wake_at_key(K1, 2.0);
        tx.wake_at_key(K2, 10.0);
        false
    }));
    rt.schedule_pending_wakes();
    rt.state = Mode::CancelK2;
    advance_manual_clock(&mut rt, 2.1);
    assert_eq!(rt.resting_wake(), Some(false), "cancelling K2 needs no redraw");
    rt.resting_wake_frame(false);
    assert_eq!(rt.wake_deadline(), None, "K1 spent and K2 cancelled");

    // StepThenCancel in resting_wake must not claim a frame is needed.
    assert!(!rt.update_if(|_, tx| {
        tx.wake_at_key(K1, 4.0);
        false
    }));
    rt.schedule_pending_wakes();
    rt.state = Mode::StepThenCancel;
    advance_manual_clock(&mut rt, 2.0);
    assert_eq!(rt.resting_wake(), Some(false));
    rt.resting_wake_frame(false);
    assert_eq!(rt.wake_deadline(), None);

    // StepKeyed (`wake_after_key(K1, ZERO)`) asks for a frame just like `wake_after(ZERO)`.
    assert!(!rt.update_if(|_, tx| {
        tx.wake_at_key(K1, 6.0);
        false
    }));
    rt.schedule_pending_wakes();
    rt.state = Mode::StepKeyed;
    advance_manual_clock(&mut rt, 2.0);
    assert_eq!(rt.resting_wake(), Some(true));
    rt.resting_wake_frame(false);
    assert!(rt.wake_deadline().is_some_and(|d| d <= rt.clock));

    // Hidden poll drains the due keyed wake when poll turns idle.
    rt.state = Mode::Idle;
    assert!(!rt.poll_hidden());
    assert_eq!(rt.wake_deadline(), None);
}

#[test]
fn unkeyed_wake_methods_still_return_unit_and_sizes_stay_within_budget() {
    let _: fn(&mut Tx, f64) = Tx::wake_at;
    let _: fn(&mut Tx, Duration) = Tx::wake_after;
    let _: fn(&mut Tx, WakeKey, f64) = Tx::wake_at_key;
    let _: fn(&mut Tx, WakeKey, Duration) = Tx::wake_after_key;
    let _: fn(&mut Tx, WakeKey) = Tx::cancel_wake;

    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
    assert_eq!(std::mem::size_of::<WakeKey>(), 8);
}

#[test]
fn scale_factor_changed_and_cx_zoom_purge_stale_masks_preserve_gpu_backing_and_keep_same_scale_warm() {
    static TEST_ICON: crate::Icon = crate::Icon {
        name: "scale-purge-box",
        view: 16.0,
        body: r#"<rect x="2" y="2" width="12" height="12" fill="currentColor"/>"#,
    };

    struct ScaleState {
        zoom: f32,
    }

    fn scale_view(s: &ScaleState, cx: &mut Cx<ScaleState>) -> El {
        cx.zoom(s.zoom);
        crate::col()
            .w_full()
            .h_full()
            .child(
                crate::col()
                    .key("card")
                    .size(260.0, 80.0)
                    .cache()
                    .child(crate::el::text("Scale purge check 12345").key("label"))
                    .child(crate::icon(&TEST_ICON, 16.0)),
            )
            .child(
                crate::el()
                    .key("retained")
                    .size(200.0, 48.0)
                    .retained_layer(crate::present::RetainedLayerSpec::new(
                        crate::present::RetainedLayerId(77),
                    ))
                    .child(crate::el::text("Retained label").key("retained_label")),
            )
    }

    fn glyph_quads(instances: &[crate::render::Instance]) -> Vec<([f32; 4], [f32; 4], [f32; 4])> {
        instances
            .iter()
            .filter(|i| i.params[1] == crate::render::KIND_GLYPH)
            .map(|i| (i.rect, i.uv, i.params))
            .collect()
    }

    // 1. Pre-first-paint scale change on an empty atlas does not falsely bump atlas resets.
    let mut rt = Runtime::new(ScaleState { zoom: 1.0 }, scale_view, (320.0, 200.0), Env::new(true, 1.0));
    rt.set_viewport((320.0, 200.0), 1.5);
    assert_eq!(rt.core().text.atlas.resets(), 0, "empty atlas skips reset on initial set_viewport");
    rt.set_viewport((320.0, 200.0), 1.0);
    assert_eq!(rt.core().text.atlas.resets(), 0);

    // 2. Render at 1x, switch to GPU-backed sparse storage, and verify steady caches are warm.
    rt.frame(0.0);
    rt.core_mut().text.atlas.release_cpu_pages();
    assert!(!rt.core_mut().text.atlas.outlines.set_backing(crate::text::OutlineBacking::Gpu));
    rt.core_mut().text.atlas.resident_caches.insert(1, 42);
    let entries_1x = rt.core().text.atlas.glyph_entries();
    let icons_1x = rt.core().text.atlas.icon_entries();
    assert!(entries_1x > 0 && icons_1x > 0, "1x frame populated glyph and icon masks");
    assert!(rt.core().paint.text_quads.len() > 0);
    assert_eq!(rt.core().text.atlas.backing(), crate::text::AtlasBacking::Gpu);
    assert_eq!(rt.core().text.atlas.resets(), 0);

    // 3. Same-scale viewport resize keeps active-scale glyphs intact and does not reset the atlas.
    rt.set_viewport((420.0, 220.0), 1.0);
    assert_eq!(rt.core().text.atlas.resets(), 0, "same-scale resize must keep active-scale masks");
    assert_eq!(rt.core().text.atlas.glyph_entries(), entries_1x);
    assert_eq!(rt.core().text.atlas.icon_entries(), icons_1x);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().text.atlas.resets(), 0);
    assert_eq!(rt.core().text.atlas.backing(), crate::text::AtlasBacking::Gpu);
    assert!(rt.core().text.atlas.data.is_empty() && rt.core().text.atlas.data.capacity() == 0);

    // 4. ScaleFactorChanged (1x -> 2x) purges stale 1x masks immediately, keeps GPU backing, and
    //    avoids double-resetting across consecutive scale updates before the next paint.
    let (clock_before, outlines_before) = (
        rt.core().text.atlas.clock(),
        rt.core().text.atlas.outlines.generation(),
    );
    rt.set_viewport((420.0, 220.0), 1.75);
    assert_eq!(rt.core().text.atlas.resets(), 1);
    rt.set_viewport((420.0, 220.0), 2.0);
    assert_eq!(rt.core().text.atlas.resets(), 1, "consecutive pre-paint scale update does not double-reset");
    assert_eq!(rt.core().text.atlas.backing(), crate::text::AtlasBacking::Gpu);
    assert_eq!(rt.core().text.atlas.outlines.backing(), crate::text::OutlineBacking::Gpu);
    assert_eq!(rt.core().text.atlas.glyph_entries(), 0);
    assert_eq!(rt.core().text.atlas.icon_entries(), 0);
    assert_eq!(rt.core().text.atlas.page_count(), 1);
    assert_eq!(rt.core().text.atlas.page_rows(0), 0);
    assert_eq!(rt.core().paint.text_quads.len(), 0);
    assert_eq!(rt.core().paint.gradient_glyphs.len(), 0);
    assert!(rt.core().text.atlas.resident_caches.is_empty());
    assert!(rt.core().text.atlas.clock() > clock_before);
    assert!(rt.core().text.atlas.outlines.generation() > outlines_before);

    // 5. Next frame at 2x packs cleanly from page 0 with zero flat CPU shadow bytes, matches a
    //    fresh 2x runtime's glyph UVs and entry counts, and re-captures retained layers cleanly.
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().text.atlas.backing(), crate::text::AtlasBacking::Gpu);
    assert!(rt.core().text.atlas.data.is_empty() && rt.core().text.atlas.data.capacity() == 0);
    assert_eq!(rt.core().text.atlas.page_count(), 1);
    assert_eq!(rt.paint_keep_mismatches(), 0, "PaintKeep stays clean after ScaleFactorChanged");
    let ret_2x = rt
        .present_layer_content(crate::present::RetainedLayerId(77))
        .expect("retained layer re-captured at 2x");
    assert_eq!(ret_2x.dpi_scale, 2.0);

    let mut fresh_2x = Runtime::new(ScaleState { zoom: 1.0 }, scale_view, (420.0, 220.0), Env::new(true, 2.0));
    fresh_2x.frame(0.0);
    assert_eq!(
        glyph_quads(&rt.instances),
        glyph_quads(&fresh_2x.instances),
        "2x glyph quads and UVs match a fresh 2x atlas (zero stale UVs)",
    );
    assert_eq!(rt.core().text.atlas.glyph_entries(), fresh_2x.core().text.atlas.glyph_entries());
    assert_eq!(rt.core().text.atlas.icon_entries(), fresh_2x.core().text.atlas.icon_entries());

    // 6. Stepping Cx::zoom (1.0 -> 1.5 at 2x display scale -> 3x effective scale) purges 2x masks,
    //    preserves GPU backing, and matches a fresh 3x runtime with zero PaintKeep mismatches.
    let resets_before_zoom = rt.core().text.atlas.resets();
    rt.update(|s, _| s.zoom = 1.5);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().text.atlas.resets(), resets_before_zoom + 1, "Cx::zoom purged 2x masks once");
    assert_eq!(rt.core().text.atlas.backing(), crate::text::AtlasBacking::Gpu);
    assert_eq!(rt.core().text.atlas.outlines.backing(), crate::text::OutlineBacking::Gpu);
    assert!(rt.core().text.atlas.data.is_empty() && rt.core().text.atlas.data.capacity() == 0);
    assert_eq!(rt.core().text.atlas.page_count(), 1);
    assert_eq!(rt.paint_keep_mismatches(), 0, "PaintKeep stays clean after Cx::zoom");
    let ret_3x = rt
        .present_layer_content(crate::present::RetainedLayerId(77))
        .expect("retained layer re-captured at 3x");
    assert_eq!(ret_3x.dpi_scale, 3.0);

    let mut fresh_3x = Runtime::new(ScaleState { zoom: 1.5 }, scale_view, (420.0, 220.0), Env::new(true, 2.0));
    fresh_3x.frame(0.0);
    assert_eq!(fresh_3x.core().text.atlas.resets(), 0, "first-commit Cx::zoom on empty atlas skips reset");
    assert_eq!(
        glyph_quads(&rt.instances),
        glyph_quads(&fresh_3x.instances),
        "zoomed glyph quads and UVs match a fresh zoomed atlas (zero stale UVs)",
    );
    assert_eq!(rt.core().text.atlas.glyph_entries(), fresh_3x.core().text.atlas.glyph_entries());
    assert_eq!(rt.core().text.atlas.icon_entries(), fresh_3x.core().text.atlas.icon_entries());
}

#[test]
fn window_focus_false_when_already_unfocused_clears_stale_modifiers_and_keys() {
    use crate::{Key, KeyModifierState, Modifier, Mods, PhysicalInput, PhysicalKeyCode, el};

    #[derive(Default)]
    struct State {
        app_focus: Vec<bool>,
        el_focus: Vec<bool>,
        press_mods: Vec<(Mods, KeyModifierState)>,
        mod_events: Vec<(Modifier, bool)>,
        focus_lost: usize,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().key("root")
            .size(120.0, 80.0)
            .focusable(true)
            .on_window_focus(|s: &mut State, f, _| s.el_focus.push(f))
            .on_press(|s: &mut State, tx: &mut Tx| s.press_mods.push((tx.mods(), tx.key_modifier_state())))
            .on_physical_input(|s: &mut State, ev, _| {
                if matches!(ev, PhysicalInput::FocusLost) {
                    s.focus_lost += 1;
                }
                false
            })
    }

    let mut rt = Runtime::new(State::default(), view, (120.0, 80.0), Env::new(true, 1.0));
    rt.set_modifier_keys(true);
    rt.hooks.on_focus = Some(|s, f, _| s.app_focus.push(f));
    rt.on_key = Some(|s, ev, _| {
        if let Key::Modifier { modifier, pressed } = ev.key {
            s.mod_events.push((modifier, pressed));
        }
        true
    });
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("root", false));
    rt.frame(0.0);

    // Initial focus -> blur fires focus callbacks once.
    rt.window_focus(true);
    rt.frame(0.0);
    rt.window_focus(false);
    rt.frame(0.0);
    assert_eq!(rt.state.app_focus, [true, false]);
    assert_eq!(rt.state.el_focus, [true, false]);
    assert_eq!(rt.state.focus_lost, 1);

    // While already unfocused, modifiers + extended modifier state + physical Fn key arrive.
    let shift_ctrl = Mods { shift: true, ctrl: true, ..Mods::default() };
    let ext = KeyModifierState::default()
        .with_caps_lock(true)
        .with_alt_graph(true)
        .with_hyper(true)
        .with_xkb_meta(true);
    rt.physical_input(PhysicalInput::Modifiers(shift_ctrl));
    rt.set_key_modifier_state(ext);
    rt.physical_input(PhysicalInput::Key {
        key: PhysicalKeyCode::Fn,
        mods: shift_ctrl,
        pressed: true,
        repeat: false,
        text: None,
        consumed_mods: Mods::default(),
    });
    rt.frame(0.0);
    assert_eq!(rt.kbd.held_mods, shift_ctrl);
    assert_eq!(rt.key_modifier_state(), ext);
    assert_eq!(rt.state.mod_events, [(Modifier::Fn, true)]);

    // Repeat window_focus(false) clears stale held_mods, extended held modifiers, and held Fn
    // without re-firing App::on_focus(false) or El::on_window_focus(false).
    let changed = {
        let (core, mut app) = rt.split_mut();
        core.window_focus(&mut app, false)
    };
    assert!(!changed, "window was already unfocused");
    assert_eq!(rt.kbd.held_mods, Mods::default());
    assert_eq!(
        rt.key_modifier_state(),
        KeyModifierState::default().with_caps_lock(true),
        "held extended modifiers clear immediately while caps_lock stays latched"
    );
    rt.frame(0.0);
    assert_eq!(rt.state.app_focus, [true, false], "App::on_focus must not re-fire");
    assert_eq!(rt.state.el_focus, [true, false], "El::on_window_focus must not re-fire");
    assert_eq!(rt.state.focus_lost, 2, "FocusLost ran to clear stale unfocused keys");
    assert_eq!(rt.state.mod_events, [(Modifier::Fn, true), (Modifier::Fn, false)]);

    // A subsequent press observes the cleared modifier state.
    rt.pointer_down(40.0, 40.0);
    rt.pointer_up(40.0, 40.0);
    rt.frame(0.0);
    assert_eq!(
        rt.state.press_mods,
        [(Mods::default(), KeyModifierState::default().with_caps_lock(true))]
    );

    // Another window_focus(false) when already clean is a complete no-op (even with caps_lock on).
    let commits_before = rt.stats.commits;
    rt.window_focus(false);
    assert!(!rt.core().keys_queued(), "clean repeat blur queues no FocusLost");
    rt.frame(0.0);
    assert_eq!(rt.stats.commits, commits_before);
    assert_eq!(rt.state.focus_lost, 2);

    // Combined #5895 + #5896: unfocused event with Shift followed by window_focus(false) in the
    // same batch lets the earlier press see Shift while still clearing held_mods afterward.
    rt.state.press_mods.clear();
    let shift = Mods { shift: true, ..Mods::default() };
    rt.physical_input(PhysicalInput::Modifiers(shift));
    rt.pointer_down(40.0, 40.0);
    rt.pointer_up(40.0, 40.0);
    rt.window_focus(false);
    rt.frame(0.0);
    assert_eq!(
        rt.state.press_mods,
        [(shift, KeyModifierState::default().with_caps_lock(true))]
    );
    assert_eq!(rt.kbd.held_mods, Mods::default());
    assert_eq!(rt.state.app_focus, [true, false]);
    assert_eq!(rt.state.el_focus, [true, false]);
}

#[test]
fn window_focus_false_when_already_unfocused_finishes_active_composition() {
    use crate::{Ime, TextEdit, TextStyle, text_input};

    #[derive(Default)]
    struct State {
        edit: TextEdit,
        app_focus: Vec<bool>,
        el_focus: Vec<bool>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .single_line()
            .key("field")
            .size(180.0, 32.0)
            .on_window_focus(|s: &mut State, f, _| s.el_focus.push(f))
            .on_edit(|s: &mut State| &mut s.edit)
    }

    let mut rt = Runtime::new(State::default(), view, (200.0, 60.0), Env::new(true, 1.0));
    rt.hooks.on_focus = Some(|s, f, _| s.app_focus.push(f));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("field", false));
    rt.frame(0.0);
    rt.window_focus(false);
    rt.frame(0.0);
    assert_eq!(rt.state.app_focus, [false]);
    assert_eq!(rt.state.el_focus, [false]);

    // Preedit opened while unfocused is committed by a repeat window_focus(false).
    rt.ime(Ime::Preedit("ni".into(), None, Vec::new()));
    rt.frame(0.0);
    assert!(rt.state.edit.preedit().is_some());
    rt.window_focus(false);
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "ni");
    assert!(rt.state.edit.preedit().is_none());
    assert_eq!(rt.state.app_focus, [false], "repeat blur must not re-fire App::on_focus");
    assert_eq!(rt.state.el_focus, [false], "repeat blur must not re-fire El::on_window_focus");
}

#[test]
fn direct_keys_lost_finishes_active_and_queued_ime_composition() {
    use crate::{Ime, TextEdit, TextStyle, text_input};

    #[derive(Default)]
    struct State {
        edit: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .single_line()
            .key("field")
            .size(180.0, 32.0)
            .on_edit(|s: &mut State| &mut s.edit)
    }

    let mut rt = Runtime::new(State::default(), view, (200.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("field", false));
    rt.frame(0.0);

    // 1. Active composition on a focused field is committed by a direct `keys_lost()` call.
    rt.ime(Ime::Preedit("ni".into(), None, Vec::new()));
    rt.frame(0.0);
    assert!(rt.state.edit.preedit().is_some());
    rt.keys_lost();
    assert!(rt.core().edit.ime_reset, "direct keys_lost must request platform IME reset");
    assert!(rt.core().keys_queued(), "direct keys_lost must wake hidden hosts for FinishIme");
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "ni");
    assert!(rt.state.edit.preedit().is_none());

    // 2. While `keys_lost` is already latched, a subsequent active composition is still finished
    //    and reported via `keys_queued()` by another direct `keys_lost()`.
    rt.ime(Ime::Preedit("hao".into(), None, Vec::new()));
    rt.frame(0.0);
    assert!(rt.state.edit.preedit().is_some());
    rt.core_mut().edit.ime_reset = false;
    rt.keys_lost();
    assert!(rt.core().edit.ime_reset);
    assert!(rt.core().keys_queued(), "repeat direct keys_lost still wakes hidden host for FinishIme");
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "nihao");
    assert!(rt.state.edit.preedit().is_none());

    // 3. Same-turn queued preedit followed immediately by direct `keys_lost()` commits cleanly.
    rt.ime(Ime::Preedit("!".into(), None, Vec::new()));
    rt.keys_lost();
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "nihao!");
    assert!(rt.state.edit.preedit().is_none());

    // 4. Clean repeat `keys_lost()` when no composition or held keys remain queues nothing.
    rt.core_mut().edit.ime_reset = false;
    rt.keys_lost();
    assert!(!rt.core().edit.ime_reset);
    assert!(!rt.core().keys_queued());
}
