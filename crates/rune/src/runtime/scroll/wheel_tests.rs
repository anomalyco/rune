use super::*;
use crate::el::{col, el, row};
use crate::{App, AppSpec, Cx, El, Env, Runtime, ScrollPos, ScrollSpec, ScrollSource, WheelEvent};

const DT_120: f64 = 1.0 / 120.0;
const DT_240: f64 = 1.0 / 240.0;
const DT_60: f64 = 1.0 / 60.0;

fn scroll_offset<S: 'static>(rt: &Runtime<S>, key: &str) -> (f64, f64) {
    let i = rt.tree.nodes.iter().position(|n| n.named(key)).expect("missing scroll node");
    let st = rt.scroll.scrolls.get(&rt.tree.nodes[i].id).expect("missing scroll state");
    (st.offset, st.x.offset)
}

#[test]
fn fast_start_reaches_early_milestones_faster_than_chromium_with_bounded_peak_step() {
    // 133-point notch (Windows 4 lines) sampled at 240 Hz.
    let notch = 133.0;
    let measure = |curve: WheelCurve| -> (f64, f64, f64) {
        let mut ease = WheelEase::new(0.0, notch, 1.0, curve);
        let mut t = 0.0;
        let mut t10 = None;
        let mut t50 = None;
        for _ in 0..480 {
            ease.advance(DT_240, false);
            t += DT_240;
            let v = ease.value();
            if t10.is_none() && v >= notch * 0.10 { t10 = Some(t); }
            if t50.is_none() && v >= notch * 0.50 { t50 = Some(t); }
            if ease.done() { break; }
        }
        assert!(ease.done(), "{curve:?} must settle");
        assert!((ease.value() - notch).abs() < 1e-6, "{curve:?} must land at target");
        // Peak single-frame step at 120 Hz.
        let mut ease_120 = WheelEase::new(0.0, notch, 1.0, curve);
        let mut prev = ease_120.value();
        let mut peak = 0.0f64;
        for _ in 0..240 {
            ease_120.advance(DT_120, false);
            let cur = ease_120.value();
            peak = peak.max((cur - prev).abs());
            prev = cur;
            if ease_120.done() { break; }
        }
        (t10.expect("10%"), t50.expect("50%"), peak)
    };

    let (ch_10, ch_50, ch_peak) = measure(WheelCurve::Chromium);
    let (fs_10, fs_50, fs_peak) = measure(WheelCurve::FastStart);

    // FastStart (0.24 s critically damped spring): ~21 ms to 10%, ~65 ms to 50%.
    assert!(fs_10 < 0.026, "FastStart 10% should be ~21 ms, got {:.1} ms", fs_10 * 1000.0);
    assert!(fs_50 < 0.072, "FastStart 50% should be ~65 ms, got {:.1} ms", fs_50 * 1000.0);
    // Chromium: ~44–50 ms to 10%, ~99–104 ms to 50%.
    assert!(ch_10 > 0.040 && ch_50 > 0.095, "Chromium milestones: 10%={:.1} ms, 50%={:.1} ms", ch_10 * 1000.0, ch_50 * 1000.0);
    assert!(fs_10 < ch_10 * 0.65 && fs_50 < ch_50 * 0.75, "FastStart must lead Chromium early");
    // Peak step at 120 Hz stays near Chromium's (~10.7 pt/frame vs ~11 pt/frame).
    assert!(fs_peak <= ch_peak + 1.5, "FastStart peak step {fs_peak:.2} pt should stay near Chromium {ch_peak:.2} pt");
}

#[test]
fn custom_cubic_bezier_and_custom_spring_curves_and_sanitization() {
    let notch = 120.0;
    let progress_at = |curve: WheelCurve, frames_240: usize| -> f64 {
        let mut ease = WheelEase::new(0.0, notch, 1.0, curve);
        for _ in 0..frames_240 {
            ease.advance(DT_240, false);
        }
        ease.value()
    };

    // Ease-out custom Bézier starts much faster than Chromium ease-in-out at 50 ms (12 frames @ 240 Hz).
    let ch = progress_at(WheelCurve::Chromium, 12);
    let ez_out = progress_at(WheelCurve::CubicBezier(0.0, 0.0, 0.58, 1.0), 12);
    assert!(ez_out > ch + 10.0, "ease-out ({ez_out:.1}) must lead Chromium ({ch:.1}) at 50 ms");

    // Faster custom spring (0.15 s) leads FastStart (0.24 s) at 40 ms (10 frames @ 240 Hz).
    let fs = progress_at(WheelCurve::FastStart, 10);
    let quick = progress_at(WheelCurve::Spring(Spring::new(0.15, 0.0)), 10);
    assert!(quick > fs + 15.0, "0.15 s spring ({quick:.1}) must lead 0.24 s FastStart ({fs:.1}) at 40 ms");

    // Catch-up time on a fresh spring ease is ignored so idle sleep never jumps the offset.
    let mut fresh_spring = WheelEase::new(0.0, notch, 1.0, WheelCurve::FastStart);
    fresh_spring.advance(5.0, true);
    assert_eq!(fresh_spring.value(), 0.0, "catch-up time before first frame must not advance fresh spring");
    assert!(!fresh_spring.done());
    fresh_spring.advance(DT_120, false);
    assert!(fresh_spring.value() > 0.0, "first real frame steps spring immediately");

    // Retargeting a spring nearer mid-flight stops cleanly without overshooting.
    let mut ease = WheelEase::new(0.0, 400.0, 1.0, WheelCurve::FastStart);
    for _ in 0..6 { ease.advance(DT_120, false); }
    let mid = ease.value();
    assert!(mid > 20.0 && mid < 250.0);
    let nearer = mid + 25.0;
    assert!(ease.retarget(nearer, 1.0));
    let mut max_seen = mid;
    for _ in 0..240 {
        ease.advance(DT_120, false);
        max_seen = max_seen.max(ease.value());
        if ease.done() { break; }
    }
    assert!(ease.done());
    assert!(max_seen <= nearer + 0.05, "critically damped wheel spring must not overshoot nearer target {nearer:.2}: max {max_seen:.2}");
    assert_eq!(ease.value(), nearer);

    // follow() shifts a spring ease cleanly without changing its displacement or velocity.
    let mut followed = WheelEase::new(100.0, 220.0, 1.0, WheelCurve::FastStart);
    followed.advance(DT_120, false);
    let before = followed.value();
    let v_before = followed.velocity();
    followed.applied(before);
    followed.follow(before + 30.0);
    assert!((followed.value() - (before + 30.0)).abs() < 1e-4);
    assert!((followed.velocity() - v_before).abs() < 1e-3);
    assert!((followed.target() - 250.0).abs() < 1e-6);

    // Non-finite Bézier and invalid Spring parameters fall back safely without panicking.
    let mut bad_bez = WheelEase::new(0.0, notch, 1.0, WheelCurve::CubicBezier(f32::NAN, 0.0, 0.5, 1.0));
    for _ in 0..120 { bad_bez.advance(DT_60, false); if bad_bez.done() { break; } }
    assert!(bad_bez.done() && bad_bez.value().is_finite());

    let mut bad_spring = WheelEase::new(0.0, notch, 1.0, WheelCurve::Spring(Spring { duration: 0.0, bounce: 2.0 }));
    for _ in 0..120 { bad_spring.advance(DT_60, false); if bad_spring.done() { break; } }
    assert!(bad_spring.done() && bad_spring.value().is_finite());
}

#[test]
fn tx_set_wheel_glide_and_curve_toggle_at_runtime_and_land_in_flight_ease() {
    fn board(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0)
            .child(col().key("board").size(200.0, 200.0).scroll_xy().child(el().size(2000.0, 2000.0)))
    }
    let mut rt = Runtime::new((), board, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);

    // Toggling while idle asks for no frame.
    assert!(!rt.update_if(|_, tx| { tx.set_wheel_glide(false); false }));
    assert!(!rt.wheel_glide());

    // With glide off, a whole notch lands immediately with zero ease frames.
    rt.wheel_event(WheelEvent::new(0.0, -120.0).at(100.0, 100.0).notch(true));
    assert!(!rt.frame(DT_60), "glide off lands notch immediately");
    assert_eq!(scroll_offset(&rt, "board").0, 120.0);

    // Re-enable glide and switch to FastStart via Tx.
    assert!(!rt.update_if(|_, tx| {
        tx.set_wheel_glide(true);
        tx.set_wheel_curve(WheelCurve::FastStart);
        false
    }));
    assert!(rt.wheel_glide());
    assert_eq!(rt.wheel_curve(), WheelCurve::FastStart);

    // Notch starts easing immediately on the first frame under FastStart.
    rt.wheel_event(WheelEvent::new(0.0, -120.0).at(100.0, 100.0).notch(true));
    assert!(rt.frame(DT_60), "FastStart notch animates");
    let after_first = scroll_offset(&rt, "board").0;
    assert!(after_first > 120.0 && after_first < 240.0, "FastStart moves on first frame: {after_first}");

    // Turning glide off mid-ease marks stale and lands at target on the next frame.
    assert!(rt.update_if(|_, tx| { tx.set_wheel_glide(false); false }), "active wheel ease needs a landing frame");
    assert!(!rt.frame(DT_60), "mid-ease set_wheel_glide(false) lands immediately");
    assert_eq!(scroll_offset(&rt, "board").0, 240.0);

    // Unclaimed on_wheel handler setting curve/glide applies to that very wheel event.
    fn observer(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0).child(
            col().key("board").size(200.0, 200.0).scroll(ScrollSpec::default())
                .on_wheel(|_: &mut (), _, tx| {
                    tx.set_wheel_glide(false);
                    false
                })
                .child(el().size(200.0, 2000.0))
        )
    }
    let mut rt2 = Runtime::new((), observer, (200.0, 200.0), Env::new(true, 1.0));
    rt2.frame(0.0);
    rt2.pointer_move(100.0, 100.0);
    rt2.wheel_event(WheelEvent::new(0.0, -120.0).at(100.0, 100.0).notch(true));
    assert!(!rt2.frame(DT_60), "unclaimed on_wheel calling set_wheel_glide(false) lands the same event");
    assert_eq!(scroll_offset(&rt2, "board").0, 120.0);
}

#[test]
fn app_wheel_curve_configures_runtime_on_both_axes() {
    fn board(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0)
            .child(col().key("board").size(200.0, 200.0).scroll_xy().child(el().size(2000.0, 2000.0)))
    }
    let mut rt = App::new(AppSpec::new("wheel-curve", (200.0, 200.0), || (), board))
        .wheel_curve(WheelCurve::FastStart)
        .headless_runtime((200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.wheel_curve(), WheelCurve::FastStart);

    // Horizontal notch uses FastStart and moves on its first frame.
    rt.wheel_event(WheelEvent::new(-120.0, 0.0).at(100.0, 100.0).notch(true));
    assert!(rt.frame(DT_60));
    let x1 = scroll_offset(&rt, "board").1;
    assert!(x1 > 0.0 && x1 < 120.0, "horizontal FastStart moves on first frame: {x1}");
    for _ in 0..120 { if !rt.frame(DT_60) { break; } }
    assert_eq!(scroll_offset(&rt, "board").1, 120.0);
}

#[derive(Default)]
struct HandState {
    hover_changes: Vec<(usize, bool)>,
    clicks: Vec<usize>,
    scrolls: std::rc::Rc<std::cell::RefCell<Vec<ScrollSource>>>,
    use_hand: bool,
}

fn interactive_list(s: &HandState, _: &mut Cx<HandState>) -> El {
    let rows = col().key("rows").w_full().children((0..40).map(|k| {
        el().key(format!("r{k}")).w_full().h(20.0)
            .on_hover_change(move |st: &mut HandState, inside, _| st.hover_changes.push((k, inside)))
            .on_press(move |st: &mut HandState| st.clicks.push(k))
    }));
    let log = s.scrolls.clone();
    let list = col().key("scroll").size(200.0, 200.0).scroll(ScrollSpec::default())
        .on_scroll_offset(move |pos: ScrollPos| log.borrow_mut().push(pos.source))
        .child(rows);
    let list = if s.use_hand {
        list.on_wheel(|_: &mut HandState, ev, tx| {
            tx.scroll_to_with_hand("scroll", 0.0, (-ev.dy).max(0.0), WheelCurve::FAST_START_SPRING);
            true
        })
    } else {
        list
    };
    col().size(200.0, 200.0).child(list)
}

#[test]
fn wheel_notch_from_rest_holds_entries_until_ease_settles() {
    let mut rt = Runtime::new(HandState::default(), interactive_list, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 110.0);
    rt.frame(DT_120);
    rt.frame(DT_120);
    assert_eq!(rt.state.hover_changes, [(5, true)], "hovering r5 at rest");

    // A mouse-wheel notch leaves r5 as it scrolls off the pointer and holds new entries until
    // the ease has landed and the hand-scroll settle window ends.
    rt.wheel_event(WheelEvent::new(0.0, -200.0).at(100.0, 110.0).notch(true));
    assert!(!rt.pointer.hover_hold().released(), "wheel_notch must not release HoverHold");

    let mut ease_frames = 0usize;
    for _ in 0..120 {
        rt.frame(DT_120);
        let easing = rt.scroll.has_active_wheel_ease();
        if easing {
            ease_frames += 1;
            assert!(
                !rt.state.hover_changes.iter().any(|&(k, inside)| inside && k != 5),
                "no passing row may enter mid-ease: {:?}",
                rt.state.hover_changes
            );
        } else {
            break;
        }
    }
    assert!(ease_frames > 3, "notch eased across multiple frames");
    assert_eq!(rt.state.hover_changes, [(5, true), (5, false)], "r5 left as carried off; r15 still waits");

    let due = rt.wake_deadline().expect("hand-scroll settle wake armed after ease lands");
    rt.frame((due - rt.clock).max(0.0));
    rt.frame(DT_120);
    assert_eq!(rt.state.hover_changes, [(5, true), (5, false), (15, true)]);
    assert!(!rt.pointer.hover_hold().held());
    assert_eq!(rt.wake_deadline(), None, "no lingering wake after hover resolves");
}

#[test]
fn horizontal_wheel_notch_from_rest_holds_entries_until_ease_settles() {
    fn tiles(_: &Vec<(usize, bool)>, _: &mut Cx<Vec<(usize, bool)>>) -> El {
        let strip = row().h_full().children((0..30).map(|k| {
            el().key(format!("t{k}")).size(40.0, 100.0)
                .on_hover_change(move |s: &mut Vec<(usize, bool)>, inside, _| s.push((k, inside)))
        }));
        col().size(200.0, 100.0).child(col().key("strip").size(200.0, 100.0).scroll_x().child(strip))
    }
    let mut rt = Runtime::new(Vec::new(), tiles, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 50.0);
    rt.frame(DT_120);
    rt.frame(DT_120);
    assert_eq!(rt.state, [(2, true)]);

    rt.wheel_event(WheelEvent::new(-200.0, 0.0).at(100.0, 50.0).notch(true));
    assert!(!rt.pointer.hover_hold().released(), "horizontal wheel notch must not release HoverHold");

    let mut ease_frames = 0usize;
    for _ in 0..120 {
        rt.frame(DT_120);
        let easing = rt.scroll.has_active_wheel_ease();
        if easing {
            ease_frames += 1;
            assert!(
                !rt.state.iter().any(|&(k, inside)| inside && k != 2),
                "no passing tile may enter mid-ease: {:?}",
                rt.state
            );
        } else {
            break;
        }
    }
    assert!(ease_frames > 3, "horizontal notch eased across multiple frames");
    assert_eq!(rt.state, [(2, true), (2, false)], "t2 left as carried off; t7 still waits");

    let due = rt.wake_deadline().expect("hand-scroll settle wake armed after ease lands");
    rt.frame((due - rt.clock).max(0.0));
    rt.frame(DT_120);
    assert_eq!(rt.state, [(2, true), (2, false), (7, true)]);
    assert!(!rt.pointer.hover_hold().held());
    assert_eq!(rt.wake_deadline(), None, "no lingering wake after horizontal hover resolves");
}

#[test]
fn scroll_to_with_hand_releases_hover_cancels_press_and_reports_direct() {
    // 1. Hover follows rows mid-glide and on_scroll_offset sees Direct + by_hand.
    let mut rt = Runtime::new(HandState { use_hand: true, ..Default::default() }, interactive_list, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 110.0);
    rt.frame(DT_120);
    rt.frame(DT_120);
    assert_eq!(rt.state.hover_changes, [(5, true)]);
    rt.state.scrolls.borrow_mut().clear();

    // App claims wheel in on_wheel and glides with Tx::scroll_to_with_hand.
    rt.wheel_event(WheelEvent::new(0.0, -200.0).at(100.0, 110.0).notch(true));
    let mut changed_mid_glide = false;
    let mut glide_frames = 0;
    for _ in 0..240 {
        rt.frame(DT_120);
        let gliding = rt.scroll.scrolls.values().any(|s| s.glide().is_some());
        if gliding {
            glide_frames += 1;
            if rt.state.hover_changes.len() > 1 {
                changed_mid_glide = true;
            }
        } else {
            break;
        }
    }
    assert!(glide_frames > 5, "scroll_to_with_hand must glide across frames");
    assert!(changed_mid_glide, "scroll_to_with_hand must release hover hold mid-glide: {:?}", rt.state.hover_changes);
    assert_eq!(rt.state.hover_changes.last(), Some(&(15, true)));
    let scrolls = rt.state.scrolls.borrow().clone();
    assert!(!scrolls.is_empty());
    assert!(
        scrolls.iter().all(|&source| source == ScrollSource::Direct),
        "scroll_to_with_hand must report ScrollSource::Direct: {scrolls:?}"
    );

    // After the hand glide settles, a regular programmatic scroll_to_with still holds hover.
    rt.frame(DT_120);
    rt.state.hover_changes.clear();
    rt.update(|_, tx| tx.scroll_to_with("scroll", 0.0, 0.0, WheelCurve::FAST_START_SPRING));
    let mut mid_prog_changes = 0;
    for _ in 0..240 {
        rt.frame(DT_120);
        if rt.scroll.scrolls.values().any(|s| s.glide().is_some()) {
            mid_prog_changes += rt.state.hover_changes.len();
        } else {
            break;
        }
    }
    assert_eq!(mid_prog_changes, 0, "regular programmatic glide still holds hover until settled");

    // 2. A held press inside the scrolled viewport is cancelled by scroll_to_with_hand
    // (so releasing after scrolling does not click), whereas programmatic scroll_to_with keeps it.
    let run_press_case = |hand: bool| -> Vec<usize> {
        let mut rt = Runtime::new(HandState::default(), interactive_list, (200.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.pointer_move(100.0, 110.0);
        rt.pointer_down(100.0, 110.0);
        rt.frame(DT_120);
        rt.update(move |_, tx| {
            if hand {
                tx.scroll_to_with_hand("scroll", 0.0, 200.0, WheelCurve::FAST_START_SPRING);
            } else {
                tx.scroll_to_with("scroll", 0.0, 200.0, WheelCurve::FAST_START_SPRING);
            }
        });
        for _ in 0..5 { rt.frame(DT_120); }
        rt.pointer_up(100.0, 110.0);
        rt.frame(DT_120);
        rt.state.clicks
    };
    assert!(run_press_case(true).is_empty(), "scroll_to_with_hand must cancel held press inside scrolled viewport");
    assert_eq!(run_press_case(false), [5], "programmatic scroll_to_with preserves held press");

    // 3. Under reduced motion, scroll_to_with_hand jumps without arming hover-hold nudge and cancels press.
    let mut rt_rm = Runtime::new(HandState::default(), interactive_list, (200.0, 200.0), Env::new(true, 1.0));
    rt_rm.set_system_reduced_motion(true);
    rt_rm.frame(0.0);
    rt_rm.pointer_move(100.0, 110.0);
    rt_rm.pointer_down(100.0, 110.0);
    rt_rm.frame(DT_120);
    rt_rm.update(|_, tx| tx.scroll_to_with_hand("scroll", 0.0, 200.0, WheelCurve::FAST_START_SPRING));
    rt_rm.frame(DT_120);
    assert_eq!(scroll_offset(&rt_rm, "scroll").0, 200.0);
    assert!(!rt_rm.pointer.hover_hold().held(), "reduced-motion hand scroll must not hold hover");
    rt_rm.pointer_up(100.0, 110.0);
    rt_rm.frame(DT_120);
    assert!(rt_rm.state.clicks.is_empty(), "reduced-motion hand scroll must cancel held press");
}

#[test]
fn clamp_bounds_lands_or_rebases_overtaken_wheel_eases_without_stretching_duration() {
    for curve in [WheelCurve::Chromium, WheelCurve::FastStart] {
        // 1. Upper clamp when collapse overtakes the target (`hi <= to < value()`): lands at `hi`.
        let mut overtaken = WheelEase::new(500.0, 480.0, 1.0, curve);
        overtaken.clamp_bounds(0.0, 470.0, 1.0);
        assert!(overtaken.done(), "{curve:?}: overtaken ease must land immediately");
        assert!(!overtaken.is_fresh(), "{curve:?}: landed ease must not stay fresh");
        assert_eq!(overtaken.value(), 470.0);
        assert_eq!(overtaken.target(), 470.0);
        // Subsequent bound growth must never spring back above `hi`.
        overtaken.clamp_bounds(0.0, 566.0, 1.0);
        overtaken.advance(DT_60, false);
        assert_eq!(overtaken.value(), 470.0, "{curve:?}: landed ease must stay at 470 after growth");

        // 2. Upper clamp when partially overtaken (`to < hi < value()`): rebases from `hi` toward `to`
        //    so next-frame bound growth steps strictly downward toward `to` without jumping back.
        let mut partial = WheelEase::new(500.0, 380.0, 1.0, curve);
        partial.clamp_bounds(0.0, 470.0, 1.0);
        assert!(!partial.done(), "{curve:?}: partially overtaken ease must keep gliding toward target");
        assert_eq!(partial.value(), 470.0, "{curve:?}: rebased start must equal hi");
        assert_eq!(partial.target(), 380.0);
        // Frame T1 advance, then Frame T2 bound growth (+96 pt).
        partial.advance(DT_60, false);
        let t1 = partial.value();
        assert!(t1 <= 470.0 + 1e-6, "{curve:?}: T1 value {t1} must not exceed hi=470");
        partial.clamp_bounds(0.0, 566.0, 1.0);
        partial.advance(DT_60, false);
        let t2 = partial.value();
        assert!(
            t2 < 470.0 && t2 < t1 + 1e-6,
            "{curve:?}: T2 value {t2} must step strictly below hi=470 (T1={t1}) even after +96 growth"
        );
        // Follow after clamp_bounds stays consistent with `applied == from`.
        let before_follow = partial.value();
        partial.applied(before_follow);
        partial.follow(before_follow);
        assert!((partial.value() - before_follow).abs() < 1e-9);

        // 3. Lower clamp symmetry (`value() < lo`): lands when `to <= lo`, rebases when `to > lo`.
        let mut low_land = WheelEase::new(10.0, 20.0, 1.0, curve);
        low_land.clamp_bounds(25.0, 200.0, 1.0);
        assert!(low_land.done() && low_land.value() == 25.0 && low_land.target() == 25.0);

        let mut low_rebase = WheelEase::new(10.0, 140.0, 1.0, curve);
        low_rebase.clamp_bounds(25.0, 200.0, 1.0);
        assert!(!low_rebase.done() && low_rebase.value() == 25.0 && low_rebase.target() == 140.0);
        low_rebase.advance(DT_60, false);
        low_rebase.advance(DT_60, false);
        assert!(low_rebase.value() > 25.0, "{curve:?}: lower rebase must step strictly above lo=25");
    }

    // 4. Repeated collapse frames never stretch a Bézier ease's remaining duration and preserve
    //    upward velocity while zeroing opposing velocity.
    let mut bez = WheelEase::new(500.0, 300.0, 1.0, WheelCurve::Chromium);
    bez.advance(DT_60, false); // consume fresh
    bez.advance(DT_60 * 3.0, false); // ~50 ms into 200 ms ease
    let v_up = bez.velocity();
    assert!(v_up < 0.0, "upward ease must have negative velocity, got {v_up}");
    let prev_remaining = match bez.kind {
        CurveKind::Bezier { duration, .. } => duration - bez.t,
        CurveKind::Spring { .. } => unreachable!(),
    };
    let hi = bez.value() - 10.0;
    bez.clamp_bounds(0.0, hi, 1.0);
    let next_dur = match bez.kind {
        CurveKind::Bezier { duration, .. } => duration,
        CurveKind::Spring { .. } => unreachable!(),
    };
    assert!(
        next_dur <= prev_remaining + 1e-9,
        "repeated clamp_bounds must cap Bézier duration to remaining ({next_dur} > {prev_remaining})"
    );
    assert!(bez.velocity() < 0.0, "upward velocity must be preserved after upper rebase");
    bez.advance(DT_60, false);
    assert!(bez.value() < hi, "rebased upward Bézier must continue strictly below hi");

    // 5. Target-only clamp (`lo <= value() <= hi`, `to > hi`) retargets cleanly into `[lo, hi]`.
    let mut target_only = WheelEase::new(100.0, 500.0, 1.0, WheelCurve::FastStart);
    target_only.advance(DT_60, false);
    let mid = target_only.value();
    assert!(mid > 100.0 && mid < 300.0);
    target_only.clamp_bounds(0.0, 300.0, 1.0);
    assert_eq!(target_only.target(), 300.0);
    assert!((target_only.value() - mid).abs() < 1e-4);
}

#[test]
fn release_pin_clears_aimed_at_end_on_in_flight_wheel_ease() {
    #[derive(Clone, Copy)]
    struct PinWheelState {
        tail_h: f32,
    }
    fn pin_wheel_view(s: &PinWheelState, _: &mut Cx<PinWheelState>) -> El {
        col()
            .key("vp")
            .size(200.0, 200.0)
            .scroll(ScrollSpec::stick_bottom())
            .child(
                col()
                    .w_full()
                    .child(el().key("body").w_full().h(600.0))
                    .child(el().key("tail").w_full().h(s.tail_h)),
            )
    }

    let mut rt = Runtime::new(PinWheelState { tail_h: 40.0 }, pin_wheel_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.set_wheel_glide(true);
    rt.frame(0.0);
    rt.frame(DT_60);
    assert_eq!(rt.scroll_pinned("vp"), Some(true));

    // Scroll up first so we are away from bottom (without latching a Precise wheel run), then
    // start a downward end-aimed wheel notch.
    rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 200.0));
    rt.frame(0.0);
    assert_eq!(rt.scroll_pinned("vp"), Some(false));
    rt.wheel_event(WheelEvent::new(0.0, -300.0).at(100.0, 100.0).notch(true));

    let vp_i = rt.tree.nodes.iter().position(|n| n.named("vp")).expect("missing vp");
    let vp_id = rt.tree.nodes[vp_i].id;
    let aimed_before = rt
        .scroll
        .scrolls
        .get(&vp_id)
        .and_then(|st| st.mode.wheel())
        .map(|c| c.ends_at_end());
    assert_eq!(aimed_before, Some(true), "downward notch to bottom must arm aimed_at_end");

    // Explicit release_stick_bottom must clear aimed_at_end on the in-flight WheelEase so tail
    // growth does not drag the wheel target to the new bottom or re-pin.
    let old_max = rt.scroll_max_f64("vp").expect("vp max").1;
    rt.update(|s, tx| {
        tx.release_stick_bottom("vp");
        s.tail_h += 96.0;
    });
    rt.frame(0.0);
    let aimed_after = rt
        .scroll
        .scrolls
        .get(&vp_id)
        .and_then(|st| st.mode.wheel())
        .map(|c| c.ends_at_end());
    assert_eq!(aimed_after, Some(false), "release_pin must clear aimed_at_end on WheelEase");

    for _ in 0..40 {
        rt.frame(DT_60);
    }
    let final_y = scroll_offset(&rt, "vp").0;
    assert!(
        final_y <= old_max + 1.0,
        "released wheel ease must not chase +96 tail growth (final={final_y}, old_max={old_max})"
    );
    assert_eq!(rt.scroll_pinned("vp"), Some(false), "released wheel ease must remain detached");
}

#[test]
fn clamp_bounds_rebased_bezier_is_strictly_monotonic_without_overshoot() {
    // Reproduces the 500 -> 380 Chromium ease with 100 ms elapsed, clamped to 420 then grown by
    // +96 to 516 at 120 Hz: clamping the rebased control point y1 into [0, y2] guarantees zero
    // late-curve overshoot/reversal near u = 1.
    let mut ease = WheelEase::new(500.0, 380.0, 1.0, WheelCurve::Chromium);
    ease.advance(DT_120, false); // consume fresh frame
    for _ in 0..12 {
        ease.advance(DT_120, false); // 100 ms elapsed
    }
    assert!(ease.value() > 420.0, "expected active value above 420 before clamp");
    ease.clamp_bounds(0.0, 420.0, 1.0);
    assert_eq!(ease.value(), 420.0);
    ease.clamp_bounds(0.0, 516.0, 1.0);

    let mut prev = ease.value();
    for step in 0..120 {
        ease.advance(DT_120, false);
        let cur = ease.value();
        assert!(
            cur <= prev,
            "rebased Chromium ease reversed at 120 Hz step {step}: {prev:.9} -> {cur:.9}"
        );
        prev = cur;
        if ease.done() {
            break;
        }
    }
    assert!(ease.done(), "rebased ease must settle");
    assert_eq!(ease.value(), 380.0);
}

#[test]
fn wheel_ease_and_grid_helpers_resist_nan_inf_and_negative_bounds_without_looping() {
    assert_eq!(device_pixel(10.3, 2.0), 10.5);
    assert_eq!(device_pixel(f64::NAN, 2.0), 0.0);
    assert_eq!(device_pixel(f64::INFINITY, 2.0), 0.0);
    assert_eq!(device_pixel(10.3, 0.0), 10.3);
    assert_eq!(device_pixel(10.3, -2.0), 10.3);
    assert_eq!(device_pixel(10.3, f64::NAN), 10.3);
    assert_eq!(device_pixel(10.3, f64::INFINITY), 10.3);
    assert_eq!(device_pixel(1e308, 2.0), 1e308);

    // Non-positive or non-finite scales must not snap an interior offset to `max`.
    assert_eq!(on_grid_or_end(10.0, 100.0, 0.0), 10.0);
    assert_eq!(on_grid_or_end(10.0, 100.0, -2.0), 10.0);
    assert_eq!(on_grid_or_end(10.0, 100.0, f64::NAN), 10.0);
    assert_eq!(on_grid_or_end(10.0, 100.0, f64::INFINITY), 10.0);
    assert_eq!(on_grid_or_end(10.0, -50.0, 1.0), 0.0);
    assert_eq!(on_grid_or_end(10.0, f64::NAN, 1.0), 0.0);
    assert_eq!(on_grid_or_end(f64::NAN, 100.0, 1.0), 0.0);
    assert_eq!(on_grid_or_end(99.8, 100.0, 2.0), 100.0);

    assert_eq!(duration(f64::NAN, 1.0), 0.0);
    assert_eq!(duration(f64::INFINITY, 1.0), 0.0);
    assert_eq!(duration(f64::NEG_INFINITY, 1.0), 0.0);
    assert!(duration(120.0, f64::NAN).is_finite() && duration(120.0, 0.0) > 0.0);
    assert!(duration(120.0, f64::INFINITY).is_finite() && duration(120.0, -1.0) > 0.0);

    for curve in [WheelCurve::Chromium, WheelCurve::FastStart] {
        for bad_at in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let rest = WheelEase::still(bad_at, curve);
            assert!(rest.done() && rest.value() == 0.0 && rest.target() == 0.0);
        }
        let bad_to = WheelEase::new(100.0, f64::NAN, 1.0, curve);
        assert!(bad_to.done() && bad_to.value() == 100.0 && bad_to.target() == 100.0);

        let overflow = WheelEase::new(-1e308, 1e308, 1.0, curve);
        assert!(overflow.done() && overflow.value().is_finite());

        let mut bad_from = WheelEase::new(f64::NAN, 120.0, 0.0, curve);
        for _ in 0..240 {
            bad_from.advance(DT_60, false);
            assert!(bad_from.value().is_finite());
            if bad_from.done() {
                break;
            }
        }
        assert!(bad_from.done() && bad_from.value() == 120.0);

        // Only +INFINITY fast-lands; NaN, zero, negative, and -INFINITY dt are ignored.
        let mut ease = WheelEase::new(0.0, 200.0, 1.0, curve);
        ease.advance(DT_60, false);
        ease.advance(DT_60, false);
        let before = ease.value();
        assert!(!ease.done() && before.is_finite());
        for bad_dt in [f64::NAN, 0.0, -DT_60, f64::NEG_INFINITY] {
            ease.advance(bad_dt, false);
            assert!(!ease.done(), "{curve:?}: dt={bad_dt} must not fast-land");
            assert_eq!(ease.value(), before, "{curve:?}: dt={bad_dt} must not poison state");
        }
        ease.follow(f64::NAN);
        ease.applied(f64::INFINITY);
        assert_eq!(ease.value(), before);
        assert!(ease.retarget(f64::NAN, 1.0));
        assert_eq!(ease.target(), 200.0);

        ease.advance(f64::INFINITY, false);
        assert!(ease.done() && ease.value() == 200.0);

        let mut bounded = WheelEase::new(50.0, 250.0, 1.0, curve);
        bounded.advance(DT_60, false);
        bounded.clamp_bounds(0.0, -20.0, f64::NAN);
        assert!(bounded.done() && bounded.value() == 0.0 && bounded.target() == 0.0);
        bounded.clamp_bounds(f64::NAN, f64::INFINITY, -1.0);
        assert!(bounded.done() && bounded.value().is_finite());
    }

    let mut tp = super::super::trackpad::State::Idle;
    for (delta, now) in [(f32::NAN, 0.0), (f32::INFINITY, 0.0), (12.0, f64::NAN)] {
        let fx = super::super::trackpad::step(
            &mut tp,
            super::super::trackpad::Event::Delta {
                id: rune_motion::NodeId(1),
                horizontal: false,
                delta,
                now,
            },
        );
        assert!(fx.into_iter().next().is_none());
    }
    assert!(tp.is_pan_idle());
}

#[test]
fn fling_xy_and_wheel_xy_sanitize_non_finite_inputs_and_delegate_valid_axis() {
    use crate::GesturePhase;

    fn board(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0).child(
            col().key("vp").size(200.0, 200.0).scroll_xy().child(el().size(2000.0, 2000.0)),
        )
    }

    let mut rt = Runtime::new((), board, (200.0, 200.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.set_wheel_glide(false);
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);
    let vp_id = rt.tree.nodes.iter().find(|n| n.named("vp")).expect("missing vp").id;

    // Non-finite coordinates and wholly non-finite deltas are ignored.
    rt.wheel_xy(f32::NAN, 100.0, -40.0, -40.0);
    rt.wheel_xy(100.0, f32::INFINITY, -40.0, -40.0);
    rt.wheel_xy(100.0, 100.0, f32::NAN, f32::NEG_INFINITY);
    assert_eq!(scroll_offset(&rt, "vp"), (0.0, 0.0));

    // A non-finite axis zeroes out while the valid axis still scrolls.
    rt.wheel_xy(100.0, 100.0, f32::NAN, -40.0);
    assert_eq!(scroll_offset(&rt, "vp"), (40.0, 0.0));
    rt.frame(0.2);
    rt.wheel_xy(100.0, 100.0, -30.0, f32::INFINITY);
    assert_eq!(scroll_offset(&rt, "vp"), (40.0, 30.0));

    // Non-finite host trackpad deltas leave offsets finite and untouched.
    rt.set_trackpad_momentum(true);
    rt.core_mut().set_host_trackpad_momentum(true);
    rt.wheel_event(
        WheelEvent::new(f32::NAN, f32::INFINITY)
            .at(100.0, 100.0)
            .phase(GesturePhase::Moved)
            .precise(true),
    );
    assert_eq!(scroll_offset(&rt, "vp"), (40.0, 30.0));
    rt.set_trackpad_momentum(false);

    // Non-finite fling coordinates are ignored.
    rt.frame(0.2);
    rt.fling_xy(f32::NAN, 100.0, -800.0, -800.0);
    rt.fling_xy(100.0, f32::NEG_INFINITY, -800.0, -800.0);
    assert_eq!(scroll_offset(&rt, "vp"), (40.0, 30.0));

    // NaN vx sanitizes to 0.0 and delegates valid vy to vertical fling instead of poisoning x.
    rt.fling_xy(100.0, 100.0, f32::NAN, -600.0);
    for _ in 0..30 {
        rt.frame(DT_60);
    }
    let (y_after, x_after) = scroll_offset(&rt, "vp");
    assert!(y_after > 40.0 && y_after.is_finite(), "expected vertical fling from vy, got {y_after}");
    assert_eq!(x_after, 30.0, "NaN vx must not move horizontal axis");

    // Infinite velocities sanitize to 0.0 without looping; huge finite vx clamps to MAX_FLING_VEL.
    rt.update(|_, tx| tx.scroll_to_instant("vp", 30.0, 40.0));
    rt.frame(0.0);
    rt.fling_xy(100.0, 100.0, f32::INFINITY, f32::NEG_INFINITY);
    assert_eq!(rt.scroll.scrolls[&vp_id].x.motion, crate::runtime::XMotion::Rest);
    rt.frame(DT_60);
    assert_eq!(scroll_offset(&rt, "vp"), (40.0, 30.0));

    rt.fling_xy(100.0, 100.0, -1e30, 0.0);
    match rt.scroll.scrolls[&vp_id].x.motion {
        crate::runtime::XMotion::Momentum(v) => {
            assert!(v.is_finite() && v != 0.0 && v.abs() <= 8000.0, "expected capped speed, got {v}");
        }
        other => panic!("expected XMotion::Momentum after huge finite vx, got {other:?}"),
    }
    for _ in 0..600 {
        if !rt.frame(DT_60) {
            break;
        }
    }
    let (yf, xf) = scroll_offset(&rt, "vp");
    assert!(yf.is_finite() && xf.is_finite() && xf > 30.0);
    assert_eq!(rt.scroll.scrolls[&vp_id].x.motion, crate::runtime::XMotion::Rest);
}

#[test]
fn queued_on_wheel_followed_by_standalone_wheel_ended_settles_trackpad_and_keeps_cancel_sticky() {
    use crate::GesturePhase;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0).child(
            col()
                .key("list")
                .size(200.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .on_wheel(|_: &mut (), _, _| false)
                .child(el().w_full().h(2000.0)),
        )
    }

    let make_rt = |host: bool| {
        let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
        rt.set_system_reduced_motion(false);
        rt.set_trackpad_momentum(true);
        if host {
            rt.core_mut().set_host_trackpad_momentum(true);
        }
        rt.frame(0.0);
        rt.pointer_move(100.0, 100.0);
        rt
    };

    // 1. Synthesized trackpad: queued Began delta + standalone wheel_ended() settles pan and coasts.
    let mut rt = make_rt(false);
    rt.frame(DT_60);
    rt.wheel_event(
        WheelEvent::new(0.0, -80.0)
            .at(100.0, 100.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    assert!(rt.has_pending_input(), "on_wheel must queue Began delta");
    rt.wheel_ended();
    assert!(matches!(rt.scroll.wheel_lock.ended_state(), Some((_, false))));
    // Non-finite `now` in wheel_delta is ignored and does not disturb ended_state.
    assert!(!rt.core_mut().scroll.wheel_delta(
        f64::NAN,
        f32::NAN,
        f32::INFINITY,
        crate::Mods::default(),
        None,
    ));
    rt.frame(DT_60);
    assert!(
        rt.scroll.trackpad_state().is_pan_idle(),
        "synthesized trackpad must not remain Panning after deferred standalone wheel_ended"
    );
    for _ in 0..300 {
        if !rt.frame(DT_60) {
            break;
        }
    }
    assert!(scroll_offset(&rt, "list").0 > 80.0, "normal deferred end should coast past 80 pt");

    // 2. Cancelled end stays sticky without refreshing `at`, and stops synthesized pan with no coast.
    let mut rt = make_rt(false);
    rt.frame(DT_60);
    rt.wheel_event(
        WheelEvent::new(0.0, -80.0)
            .at(100.0, 100.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    rt.core_mut().wheel_cancelled();
    let (cancel_at, cancelled) =
        rt.scroll.wheel_lock.ended_state().expect("cancelled ended_state");
    assert!(cancelled);
    rt.core_mut().clock += 0.25;
    rt.wheel_ended();
    assert_eq!(rt.scroll.wheel_lock.ended_state(), Some((cancel_at, true)));
    rt.frame(DT_60);
    assert!(rt.scroll.trackpad_state().is_pan_idle());
    assert!(!rt.core().has_active_trackpad_scroll());
    rt.frame(DT_60);
    assert_eq!(scroll_offset(&rt, "list").0, 80.0, "cancelled deferred end must not coast");

    // 3. Normal end upgraded to cancelled also preserves the original end timestamp.
    rt.wheel_event(
        WheelEvent::new(0.0, -40.0)
            .at(100.0, 100.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    rt.wheel_ended();
    let (end_at, was_cancelled) = rt.scroll.wheel_lock.ended_state().expect("ended_state");
    assert!(!was_cancelled);
    rt.core_mut().clock += 0.1;
    rt.core_mut().wheel_cancelled();
    assert_eq!(rt.scroll.wheel_lock.ended_state(), Some((end_at, true)));

    // 4. Host trackpad: deferred standalone wheel_ended rebounds overscroll and cancel returns Idle.
    let mut host_rt = make_rt(true);
    host_rt.frame(DT_60);
    host_rt.wheel_event(
        WheelEvent::new(0.0, 120.0)
            .at(100.0, 100.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    host_rt.wheel_ended();
    host_rt.frame(DT_60);
    for _ in 0..240 {
        if !host_rt.frame(DT_60) {
            break;
        }
    }
    assert_eq!(scroll_offset(&host_rt, "list").0, 0.0, "host trackpad stretch must rebound to 0");

    let mut host_cancel = make_rt(true);
    host_cancel.frame(DT_60);
    host_cancel.wheel_event(
        WheelEvent::new(0.0, -40.0)
            .at(100.0, 100.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    host_cancel.core_mut().wheel_cancelled();
    host_cancel.frame(DT_60);
    assert!(!host_cancel.scroll.trackpad_state().is_active());
    assert_eq!(scroll_offset(&host_cancel, "list").0, 40.0);
}

#[test]
fn queued_multi_delta_wheel_defers_end_once_and_clamps_travel_overflow() {
    use crate::GesturePhase;
    use crate::runtime::scroll_trackpad as tp;

    fn view_with(listen: bool) -> El {
        let mut list = col().key("list").size(200.0, 200.0).scroll(ScrollSpec { stick_bottom: false });
        if listen { list = list.on_wheel(|_: &mut (), _, _| false); }
        col().size(200.0, 200.0).child(list.child(el().w_full().h(10_000.0)))
    }
    fn queued(_: &(), _: &mut Cx<()>) -> El { view_with(true) }
    fn plain(_: &(), _: &mut Cx<()>) -> El { view_with(false) }
    let make = |listen: bool, host: bool| {
        let view: fn(&(), &mut Cx<()>) -> El = if listen { queued } else { plain };
        let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
        rt.set_system_reduced_motion(false);
        rt.set_trackpad_momentum(true);
        if host { rt.core_mut().set_host_trackpad_momentum(true); }
        rt.frame(0.0);
        rt.pointer_move(100.0, 100.0);
        rt.frame(DT_60);
        rt
    };
    let moved = |dy: f32| WheelEvent::new(0.0, dy).at(100.0, 100.0).phase(GesturePhase::Moved).precise(true);
    let settle = |rt: &mut Runtime<()>| {
        for _ in 0..600 { if !rt.frame(DT_60) { break; } }
        scroll_offset(rt, "list").0
    };

    // 3x queued Moved deltas drained from detached pending_actions: deferred end fires strictly
    // once after the last delta, matching the momentum of a single -120 pt delta.
    let mut multi = make(true, false);
    multi.wheel_began();
    for _ in 0..3 { multi.wheel_event(moved(-40.0)); }
    multi.wheel_ended();
    multi.frame(DT_60);
    assert!(multi.scroll.trackpad_state().is_pan_idle());
    assert!(multi.core().has_active_trackpad_scroll(), "momentum must survive detached drain");
    assert!(!multi.core().wheel_queued(None), "detached wheel count must clear after drain");
    let y_multi = settle(&mut multi);

    let mut single = make(true, false);
    single.wheel_began();
    single.wheel_event(moved(-120.0));
    single.wheel_ended();
    single.frame(DT_60);
    let y_single = settle(&mut single);
    assert!(y_multi > 120.0 && (y_multi - y_single).abs() < 1e-3, "multi={y_multi} single={y_single}");

    // Cancelled multi-delta gesture settles once with zero coast after applying all 3 deltas.
    let mut cancel = make(true, false);
    cancel.wheel_began();
    for _ in 0..3 { cancel.wheel_event(moved(-40.0)); }
    cancel.core_mut().wheel_cancelled();
    cancel.frame(DT_60);
    assert!(cancel.scroll.trackpad_state().is_pan_idle() && !cancel.core().has_active_trackpad_scroll());
    assert_eq!(scroll_offset(&cancel, "list").0, 120.0);

    // Extreme finite deltas saturating f32::MAX + f32::MAX must never overflow travel to inf/NaN.
    for delta in [f32::MAX, f32::MIN] {
        let mut synth = make(true, false);
        let id = synth.tree.nodes.iter().find(|n| n.named("list")).expect("list").id;
        let mut state = tp::State::Idle;
        let _ = tp::step(&mut state, tp::Event::Began { now: 0.0 });
        let _ = tp::step(&mut state, tp::Event::Delta { id, horizontal: false, delta, now: DT_60 });
        let mut saw_pan = false;
        for eff in tp::step(&mut state, tp::Event::Delta { id, horizontal: false, delta, now: 2.0 * DT_60 }) {
            if let tp::Effect::Pan { travel, .. } = eff {
                assert!(travel.is_finite(), "travel overflowed for delta={delta}: {travel}");
                saw_pan = true;
            }
        }
        assert!(saw_pan);
        synth.wheel_began();
        synth.wheel_event(moved(delta));
        synth.wheel_event(moved(delta));
        synth.frame(DT_60);
        let sdbg = format!("{:?}", synth.scroll.trackpad_state());
        assert!(scroll_offset(&synth, "list").0.is_finite() && sdbg.contains("Panning") && !sdbg.contains("inf") && !sdbg.contains("NaN"), "{sdbg}");
        synth.wheel_ended();
        synth.frame(DT_60);
        assert!(scroll_offset(&synth, "list").0.is_finite());

        let mut host = make(false, true);
        host.wheel_began();
        host.wheel_event(moved(delta));
        host.wheel_event(moved(delta));
        let hdbg = format!("{:?}", host.scroll.trackpad_state());
        assert!(scroll_offset(&host, "list").0.is_finite() && hdbg.contains("Panning") && !hdbg.contains("inf") && !hdbg.contains("NaN"), "{hdbg}");
    }
}
