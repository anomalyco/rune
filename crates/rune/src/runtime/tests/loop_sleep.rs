use super::*;


#[test]
fn delayed_loops_sleep_on_the_shared_deadline_and_resume_after_native_idle() {
    fn view(s: &(f32, f32), cx: &mut Cx<(f32, f32)>) -> El {
        cx.time_scale(s.1);
        el().size(100.0, 100.0).opacity(s.0).child(el().size(20.0, 20.0)
            .looping(rune_motion::LoopSpec::opacity(1.0, 2.0, 0.0, 1.0)))
    }
    let make = |opacity, scale| Runtime::new((opacity, scale), view, (100.0, 100.0), Env::new(true, 1.0));
    let mut rt = make(1.0, 1.0);
    assert!(!rt.frame(0.0));
    assert_eq!(rt.wake_deadline(), Some(2.0));
    let commits = rt.stats.commits;
    assert!(!rt.frame(1.0));
    assert_eq!(rt.wake_deadline(), Some(2.0));
    assert!(rt.frame(1.0), "a zero-opacity first pose must still start the loop");
    assert_eq!(rt.stats.commits, commits);
    assert_eq!(rt.wake_deadline(), None);
    let mut rt = make(1.0, 1.0);
    rt.frame(0.0);
    rt.wall_start = Some(crate::time::now() - std::time::Duration::from_secs(1));
    assert!(!rt.frame(1.0 / 120.0));
    assert!((rt.wake_deadline().unwrap() - 2.0).abs() < 0.001, "an input during idle must not postpone the loop");
    rt.wall_start = Some(crate::time::now() - std::time::Duration::from_secs(2));
    assert!(rt.frame(1.0 / 120.0));
    assert!((rt.t - 2.0).abs() < 0.001, "idle dt must not postpone the start again");
    let mut rt = make(1.0, 0.5);
    assert!(!rt.frame(0.0));
    assert_eq!(rt.wake_deadline(), Some(4.0));
    rt.set_live_visible(false);
    assert_eq!(rt.wake_deadline(), None);
    rt.frame(0.0);
    assert_eq!(rt.wake_deadline(), None);
    for (opacity, scale) in [(0.0, 1.0), (1.0, 0.0)] {
        let mut rt = make(opacity, scale);
        assert!(!rt.frame(0.0));
        assert_eq!(rt.wake_deadline(), None);
    }
}

#[test]
fn cycles_share_deadlines_and_sleep_when_hidden_by_hover_groups() {
    fn view(hidden: &bool, _: &mut Cx<bool>) -> El {
        el().size(100.0, 100.0).hover_group().child(el().key("cycle").size(20.0, 20.0)
            .group_opacity(if *hidden { 0.0 } else { 1.0 }, 1.0)
            .cycle(crate::Cycle { period: 1.0, phase: 0.0,
                stops: &[(0.0, 0.0), (0.5, 1.0), (1.0, 0.0)], still: 0.4, fps: 30.0 }))
    }
    let mut rt = Runtime::new(false, view, (100.0, 100.0), Env::new(true, 1.0));
    assert!(!rt.frame(0.0), "cycles must sleep rather than request continuous frames");
    assert!((rt.wake_deadline().unwrap() - 1.0 / 30.0).abs() < 1e-7);
    assert_eq!(rt.motion.loops_len(), 1);
    let commits = rt.stats.commits;
    rt.frame(0.5);
    assert_eq!(rt.stats.commits, commits);
    assert!((rt.ambient.unwrap() - 1.0 / 30.0).abs() < 1e-7);
    // A new rest fades on the element's motion; an instant one lands in the frame.
    rt.update(|s, tx| { tx.instant(); *s = true }); rt.frame(0.0);
    assert_eq!(rt.wake_deadline(), None, "group-opacity zero must not wake");
    rt.update(|s, tx| { tx.instant(); *s = false }); rt.frame(0.0);
    assert!(rt.wake_deadline().is_some());
    rt.set_live_visible(false); rt.frame(0.0);
    assert_eq!(rt.wake_deadline(), None);
    rt.set_live_visible(true); rt.frame(0.0);
    assert!(rt.wake_deadline().is_some());
    rt.set_system_reduced_motion(true); rt.frame(0.0);
    assert!(rt.reduced_motion());
    assert!(rt.scene.store().reduced_motion());
    assert_eq!(rt.wake_deadline(), None);
}

#[test]
fn loops_sleep_below_one_8_bit_step_of_opacity() {
    fn view(rest: &f32, _: &mut Cx<f32>) -> El {
        el().size(100.0, 100.0).hover_group().child(el().key("cycle").size(20.0, 20.0)
            .group_opacity(*rest, 1.0)
            .cycle(crate::Cycle { period: 1.0, phase: 0.0,
                stops: &[(0.0, 0.0), (0.5, 1.0), (1.0, 0.0)], still: 0.4, fps: 30.0 }))
    }
    for (rest, wakes) in [(0.003, false), (0.005, true)] {
        let mut rt = Runtime::new(rest, view, (100.0, 100.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert_eq!(rt.wake_deadline().is_some(), wakes, "rest opacity {rest}");
    }
}

#[test]
fn loops_sleep_offscreen_hidden_reduced_and_after_exit() {
    fn view(s: &(f32, bool, bool), cx: &mut Cx<(f32, bool, bool)>) -> El {
        cx.reduced_motion(s.2);
        let mut root = col().key("root").size(100.0, 100.0).clip_soft(0.0);
        if s.1 {
            root = root.child(el().key("loop").absolute(0.0, s.0).size(20.0, 20.0).fill(Color::WHITE)
                .looping(rune_motion::LoopSpec::opacity(1.0, 0.0, 0.4, 1.0)));
        }
        root
    }
    for (y, shown, reduced, active) in [(0.0, true, false, true), (200.0, true, false, false),
        (0.0, false, false, false), (0.0, true, true, false)] {
        let mut rt = Runtime::new((y, shown, reduced), view, (100.0, 100.0), Env::new(true, 2.0));
        assert_eq!(rt.frame(0.0), active);
        // Model the shell's scheduling gate: zero requested frames over ten seconds at rest.
        let mut requested = 0;
        for _ in 0..1200 { if rt.animating { requested += 1; rt.frame(1.0 / 120.0); } }
        assert_eq!(requested, if active { 1200 } else { 0 });
        if active {
            rt.state.1 = false; rt.invalidate(); rt.frame(0.0);
            assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("loop") && e.opacity > 0.0));
            for _ in 0..240 { rt.frame(1.0 / 120.0); }
            assert!(!rt.animating);
            assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some("loop")));
        }
    }
}

#[test]
fn slides_sweep_through_their_clip_and_sleep_when_hidden_or_reduced() {
    type S = (bool, bool, Option<rune_motion::Easing>);
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.reduced_motion(s.1);
        let mut track = crate::row().key("track").size(100.0, 8.0).clip_soft(0.0);
        if s.0 {
            let mut spec = rune_motion::LoopSpec::slide(1.0, [-1.0, 0.0], [4.0, 0.0]);
            if let Some(e) = s.2 { spec = spec.easing(e); }
            track = track.child(el().key("bar").w_frac(0.25).h_full().fill(Color::WHITE).looping(spec));
        }
        col().size(100.0, 100.0).child(track)
    }
    let bar = |rt: &Runtime<S>| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some("bar")).map(|e| e.rect[0])
    };
    for easing in [None, Some(rune_motion::Easing::LINEAR)] {
        let mut rt = Runtime::new((true, false, easing), view, (100.0, 100.0), Env::new(true, 2.0));
        assert!(rt.frame(0.0), "a slide starting outside its clip must still run");
        assert_eq!(bar(&rt), Some(-25.0));
        let mut xs = Vec::new();
        for _ in 0..128 { assert!(rt.frame(1.0 / 128.0)); xs.push(bar(&rt).unwrap()); }
        assert!((xs[63] - 37.5).abs() < 0.01, "halfway through the period is the sweep's midpoint: {}", xs[63]);
        assert!(xs[..127].windows(2).all(|w| w[1] >= w[0]));
        if easing == Some(rune_motion::Easing::LINEAR) {
            let step = 125.0 / 128.0;
            assert!(xs[..126].windows(2).all(|w| (w[1] - w[0] - step).abs() < 0.05));
        }
        assert_eq!(xs[127], -25.0, "the sweep wraps");
        rt.state.0 = false; rt.invalidate();
        for _ in 0..240 { rt.frame(1.0 / 120.0); }
        assert!(!rt.animating);
        let mut rt = Runtime::new((true, true, easing), view, (100.0, 100.0), Env::new(true, 2.0));
        assert!(!rt.frame(0.0));
        assert_eq!(bar(&rt), Some(37.5), "reduced motion holds the midpoint");
        let mut rt = Runtime::new((true, false, easing), view, (100.0, 100.0), Env::new(true, 2.0));
        rt.frame(0.0);
        rt.set_live_visible(false);
        assert!(!rt.frame(1.0 / 120.0));
    }
}

#[test]
fn delayed_opacity_handoff_never_overprints_the_outgoing_label() {
    use rune_motion::AnimExt;
    fn view(s: &(bool, bool), cx: &mut Cx<(bool, bool)>) -> El {
        cx.reduced_motion(s.1);
        let fade = |show| rune_motion::Curve::ease_in_out(0.18).delay(if show { 0.18 } else { 0.0 });
        col().child(el().key("copy").size(28.0, 28.0).opacity(if s.0 { 0.0 } else { 1.0 }).opacity_motion(fade(!s.0)))
            .child(el().key("working").size(28.0, 28.0).opacity(if s.0 { 1.0 } else { 0.0 }).opacity_motion(fade(s.0)))
    }
    for reduced in [false, true] {
        let mut rt = Runtime::new((false, reduced), view, (100.0, 100.0), Env::new(true, 2.0));
        rt.frame(0.0);
        for busy in [true, false] {
            rt.state.0 = busy;
            rt.invalidate();
            for _ in 0..60 {
                rt.frame(1.0 / 120.0);
                let alpha = |key| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().opacity;
                assert!(alpha("copy").min(alpha("working")) < 0.001);
            }
            assert!(!rt.animating);
        }
    }
}

#[test]
fn paced_rotation_wakes_on_its_own_timer_turns_icon_and_keeps_default_continuous() {
    static SPIN_ICON: crate::Icon = crate::Icon {
        name: "test-paced-spin",
        view: 16.0,
        body: r#"<path d="M8 2A6 6 0 0 1 13.258 10.89" stroke="currentColor" stroke-width="2" stroke-linecap="round" fill="none"/>"#,
    };
    struct S {
        fps: f32,
        delay: f64,
        y: f32,
        opacity: f32,
        reduced: bool,
        time_scale: f32,
        node_scale: f32,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.reduced_motion(s.reduced);
        cx.time_scale(s.time_scale);
        let spec = rune_motion::LoopSpec { delay: s.delay, ..rune_motion::LoopSpec::rotation(1.0).fps(s.fps) };
        col().size(100.0, 100.0).clip_soft(0.0).child(
            crate::icon(&SPIN_ICON, 16.0)
                .key("spinner")
                .absolute(0.0, s.y)
                .color(Color::WHITE)
                .opacity(s.opacity)
                .time_scale(s.node_scale)
                .looping(spec),
        )
    }
    let icon_turn = |rt: &Runtime<S>| -> f32 {
        rt.core()
            .instances
            .iter()
            .find(|q| q.kind() == Some(crate::render::Kind::Glyph))
            .expect("spinner icon instance drawn")
            .params[0]
    };
    let base = || S { fps: 24.0, delay: 0.0, y: 0.0, opacity: 1.0, reduced: false, time_scale: 1.0, node_scale: 1.0 };

    // Default LoopSpec::rotation(1.0) stays continuous (display rate) with no timer wake.
    let mut continuous = Runtime::new(S { fps: crate::Cycle::DISPLAY_RATE, ..base() }, view, (100.0, 100.0), Env::new(true, 1.0));
    assert!(continuous.frame(0.0), "default rotation keeps requesting continuous frames");
    assert_eq!(continuous.wake_deadline(), None);
    assert_eq!(continuous.ambient, None);

    // Paced 24 Hz rotation does not request continuous frames; it wakes on its own timer and draws ~24 frames/s.
    let mut rt = Runtime::new(base(), view, (100.0, 100.0), Env::new(true, 1.0));
    assert!(!rt.frame(0.0), "paced rotation must sleep between timer wakes instead of requesting display-rate frames");
    assert!((rt.wake_deadline().expect("wake armed") - 1.0 / 24.0).abs() < 1e-9);
    assert!((rt.ambient.expect("ambient interval") - (1.0 / 24.0) as f32).abs() < 1e-7);
    assert_eq!(icon_turn(&rt), 0.0);

    let commits = rt.stats.commits;
    let mut frames = 0usize;
    let mut prev_turn = icon_turn(&rt);
    while let Some(due) = rt.wake_deadline() {
        if due > 1.0 + 1e-6 { break; }
        let dt = due - rt.clock;
        assert!(!rt.frame(dt), "paced rotation stays timer-driven on frame {frames}");
        frames += 1;
        let turn = icon_turn(&rt);
        let expected = (due % 1.0) as f32 * core::f32::consts::TAU;
        let raw = (turn - expected).abs();
        let diff = raw.min((raw - core::f32::consts::TAU).abs());
        assert!(diff < 1e-3, "frame {frames} at {due:.4}s: turn {turn} != expected {expected}");
        if frames < 24 {
            assert_ne!(turn, prev_turn, "icon instance must advance its rotation on each wake");
        }
        prev_turn = turn;
    }
    assert_eq!(frames, 24, "a 24 Hz rotation draws 24 frames over 1 second");
    assert_eq!(rt.stats.commits, commits, "timer wakes must not rebuild the view");

    // Native shell capped dt (e.g. 1/30 s) on a 24 Hz wake still advances rotation by the full 1/24 s.
    let mut capped = Runtime::new(base(), view, (100.0, 100.0), Env::new(true, 1.0));
    capped.wall_start = Some(crate::time::now());
    assert!(!capped.frame(0.0));
    capped.wall_start = Some(crate::time::now() - std::time::Duration::from_secs_f64(1.0 / 24.0));
    assert!(!capped.frame(1.0 / 30.0));
    let expected_step = core::f32::consts::TAU / 24.0;
    assert!((icon_turn(&capped) - expected_step).abs() < 0.02, "capped dt keeps phase on clock: got {}", icon_turn(&capped));

    // A 24 Hz wake must not keep a 120 Hz display link active.
    let mut dl = Runtime::new(base(), view, (100.0, 100.0), Env::new(true, 1.0));
    dl.wall_start = Some(crate::time::now());
    assert!(!dl.frame(0.0));
    let next_120hz = crate::time::now() + std::time::Duration::from_secs_f64(1.0 / 120.0);
    assert!(!crate::window::timer_wants_frame(&dl, Some(next_120hz)), "24 Hz timer releases 120 Hz display link");

    // Delay sleeps until pending_start, then wakes at 24 Hz.
    let mut delayed = Runtime::new(S { delay: 0.5, ..base() }, view, (100.0, 100.0), Env::new(true, 1.0));
    assert!(!delayed.frame(0.0));
    assert_eq!(delayed.wake_deadline(), Some(0.5));
    assert!(!delayed.frame(0.5));
    assert!((delayed.wake_deadline().expect("paced wake after delay") - (0.5 + 1.0 / 24.0)).abs() < 1e-9);

    // time_scale(0.5) keeps 24 Hz wakes while turning at half angular speed.
    let mut half = Runtime::new(S { time_scale: 0.5, ..base() }, view, (100.0, 100.0), Env::new(true, 1.0));
    assert!(!half.frame(0.0));
    assert!((half.wake_deadline().expect("wake") - 1.0 / 24.0).abs() < 1e-9);
    assert!(!half.frame(1.0 / 24.0));
    assert!((icon_turn(&half) - core::f32::consts::TAU / 48.0).abs() < 1e-4);

    // Reduced motion, hidden window, offscreen, sub-1/255 opacity, and paused clocks all sleep with no wake.
    for (label, s) in [
        ("reduced", S { reduced: true, ..base() }),
        ("offscreen", S { y: 200.0, ..base() }),
        ("sub-8bit-opacity", S { opacity: 0.003, ..base() }),
        ("window-paused", S { time_scale: 0.0, ..base() }),
        ("node-paused", S { node_scale: 0.0, ..base() }),
    ] {
        let mut r = Runtime::new(s, view, (100.0, 100.0), Env::new(true, 1.0));
        assert!(!r.frame(0.0), "{label}: must not animate continuously");
        assert_eq!(r.wake_deadline(), None, "{label}: must arm no wake");
    }
    rt.set_live_visible(false);
    assert!(!rt.frame(0.0));
    assert_eq!(rt.wake_deadline(), None, "hidden window must arm no wake");

    // Wall-clock stepped OpacityCycle keeps its existing behaviour under time_scale(0.0).
    fn cycle_view(&(win_scale, node_scale): &(f32, f32), cx: &mut Cx<(f32, f32)>) -> El {
        cx.time_scale(win_scale);
        el().size(100.0, 100.0).child(
            el().key("cycle")
                .size(20.0, 20.0)
                .time_scale(node_scale)
                .cycle(crate::Cycle {
                    period: 1.0,
                    phase: 0.0,
                    stops: &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)],
                    still: 0.5,
                    fps: 30.0,
                }),
        )
    }
    for (label, scales) in [("window-paused-cycle", (0.0, 1.0)), ("node-paused-cycle", (1.0, 0.0))] {
        let mut r = Runtime::new(scales, cycle_view, (100.0, 100.0), Env::new(true, 1.0));
        assert!(!r.frame(0.0), "{label}: stays timer-driven");
        assert!(r.wake_deadline().is_some(), "{label}: wall-clock stepped cycle keeps arming its timer");
    }
}

#[test]
fn toggling_reduced_motion_snaps_active_loop_and_clears_loops_shown() {
    fn view(rm: &bool, cx: &mut Cx<bool>) -> El {
        cx.reduced_motion(*rm);
        el().size(100.0, 100.0).child(
            el().key("spinner")
                .size(24.0, 24.0)
                .fill(Color::WHITE)
                .looping(rune_motion::LoopSpec::rotation(1.0)),
        )
    }

    let mut rt = Runtime::new(false, view, (100.0, 100.0), Env::new(true, 1.0));
    assert!(rt.frame(1.0 / 60.0), "active spin loop requests continuous frames");

    rt.update(|rm, _| *rm = true);
    assert!(!rt.frame(1.0 / 60.0), "enabling reduced_motion must stop continuous loop frames immediately");
    assert_eq!(rt.wake_deadline(), None);
    assert!(!rt.core().loops_shown(), "loops_shown() must be false under reduced_motion");
}
