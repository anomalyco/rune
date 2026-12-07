//! Deterministic unit tests for `LoopSpec::slide` `.fps()` pacing, flat `Easing::Piecewise`
//! dwell sleep, and the translating marquee `CyclePaint::loop_step` fast path (`#4316`).

use crate::render::{Instance, KIND_GLYPH, KIND_RECT};
use crate::{Color, Cx, Easing, El, Env, LoopSpec, Runtime, TextStyle, Tx, el, row, text};

fn inst_bytes(instances: &[Instance]) -> &[u8] {
    bytemuck::cast_slice(instances)
}

#[test]
fn el_and_tx_sizes_unchanged() {
    assert_eq!(std::mem::size_of::<El>(), 192);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

#[test]
fn slide_fps_schedules_quiet_timer_wakes_and_releases_display_link() {
    #[derive(Clone, Copy)]
    struct S {
        fps: f32,
        eased: bool,
        delay: f64,
        time_scale: f32,
        node_scale: f32,
        reduced: bool,
        y: f32,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.time_scale(s.time_scale);
        cx.reduced_motion(s.reduced);
        let mut spec = LoopSpec::slide(2.0, [0.0, 0.0], [-0.5, 0.0]);
        if s.eased {
            spec = spec.easing(Easing::LINEAR);
        }
        spec = spec.fps(s.fps);
        spec.delay = s.delay;
        el().size(200.0, 40.0).child(
            el().absolute(20.0, s.y)
                .size(160.0, 24.0)
                .clip_fade(8.0, 0.0, 8.0, 0.0)
                .child(
                    el().key("bar")
                        .size(120.0, 24.0)
                        .fill(Color::WHITE)
                        .time_scale(s.node_scale)
                        .looping(spec),
                ),
        )
    }
    let base = S {
        fps: 30.0,
        eased: false,
        delay: 0.0,
        time_scale: 1.0,
        node_scale: 1.0,
        reduced: false,
        y: 8.0,
    };

    // Unpaced Slide and SlideEased remain continuous (display rate) with no timer wake.
    for eased in [false, true] {
        let mut rt = Runtime::new(
            S { fps: crate::Cycle::DISPLAY_RATE, eased, ..base },
            view,
            (200.0, 40.0),
            Env::new(true, 1.0),
        );
        assert!(rt.frame(0.0), "eased={eased}: default slide stays continuous");
        assert_eq!(rt.wake_deadline(), None);
        assert_eq!(rt.ambient, None);
    }

    // Paced 30 Hz Slide & SlideEased sleep on timer wakes instead of requesting vblank.
    for eased in [false, true] {
        let mut rt = Runtime::new(S { eased, ..base }, view, (200.0, 40.0), Env::new(true, 1.0));
        assert!(!rt.frame(0.0), "eased={eased}: 30 Hz slide must not request continuous vblank");
        let expected = 1.0 / 30.0;
        assert!((rt.wake_deadline().expect("wake armed") - expected).abs() < 1e-9);
        assert!((rt.ambient.expect("ambient set") - expected as f32).abs() < 1e-7);

        let commits = rt.stats.commits;
        let mut wakes = 0usize;
        while let Some(due) = rt.wake_deadline() {
            if due > 1.0 + 1e-9 {
                break;
            }
            assert!(!rt.frame(due - rt.clock));
            wakes += 1;
        }
        assert_eq!(wakes, 30, "eased={eased}: 30 Hz slide draws 30 frames/s");
        assert_eq!(rt.stats.commits, commits, "timer wakes must not rebuild the view");
    }

    // A 30 Hz wake must release a 144 Hz display link.
    let mut dl = Runtime::new(base, view, (200.0, 40.0), Env::new(true, 1.0));
    dl.wall_start = Some(crate::time::now());
    assert!(!dl.frame(0.0));
    let next_144hz = crate::time::now() + std::time::Duration::from_secs_f64(1.0 / 144.0);
    assert!(!crate::window::timer_wants_frame(&dl, Some(next_144hz)));

    // Delay sleeps to pending_start, then wakes at 30 Hz.
    let mut delayed = Runtime::new(S { delay: 0.4, ..base }, view, (200.0, 40.0), Env::new(true, 1.0));
    assert!(!delayed.frame(0.0));
    assert_eq!(delayed.wake_deadline(), Some(0.4));
    assert!(!delayed.frame(0.4));
    assert!((delayed.wake_deadline().unwrap() - (0.4 + 1.0 / 30.0)).abs() < 1e-9);

    // Paused clocks, reduced motion, and offscreen slides arm no wake.
    for (label, s) in [
        ("reduced", S { reduced: true, ..base }),
        ("offscreen", S { y: 200.0, ..base }),
        ("window-paused", S { time_scale: 0.0, ..base }),
        ("node-paused", S { node_scale: 0.0, ..base }),
    ] {
        let mut r = Runtime::new(s, view, (200.0, 40.0), Env::new(true, 1.0));
        assert!(!r.frame(0.0), "{label}: must sleep");
        assert_eq!(r.wake_deadline(), None, "{label}: must arm no wake");
    }
}

#[test]
fn piecewise_flat_dwell_sleeps_then_wakes_promptly_across_lead_mid_and_wrap() {
    const LEAD: &[[f32; 2]] = &[[0.0, 0.0], [0.20, 0.0], [1.0, 1.0]];
    const MID: &[[f32; 2]] = &[[0.0, 0.0], [0.40, 0.5], [0.60, 0.5], [1.0, 1.0]];
    const WRAP: &[[f32; 2]] = &[[0.0, 0.0], [0.20, 0.0], [0.50, 1.0], [0.80, 0.0], [1.0, 0.0]];

    #[derive(Clone, Copy)]
    struct S {
        stops: &'static [[f32; 2]],
        period: f64,
        fps: f32,
        time_scale: f32,
        node_scale: f32,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.time_scale(s.time_scale);
        let spec = LoopSpec::slide(s.period, [0.0, 0.0], [-0.5, 0.0])
            .easing(Easing::Piecewise(s.stops))
            .fps(s.fps);
        el().size(200.0, 40.0).child(
            el().absolute(20.0, 8.0).size(160.0, 24.0).clip_fade(8.0, 0.0, 8.0, 0.0).child(
                el().size(120.0, 24.0).fill(Color::WHITE).time_scale(s.node_scale).looping(spec),
            ),
        )
    }

    // 1. Unpaced leading dwell [0.0, 0.20) on period 7.5 s sleeps straight to 1.5 s, then goes active.
    let end_lead = f64::from(0.20f32) * 7.5;
    let mut rt = Runtime::new(
        S { stops: LEAD, period: 7.5, fps: 0.0, time_scale: 1.0, node_scale: 1.0 },
        view,
        (200.0, 40.0),
        Env::new(true, 1.0),
    );
    assert!(!rt.frame(0.0), "leading dwell must not request continuous vblank");
    assert!((rt.wake_deadline().expect("dwell wake") - end_lead).abs() < 1e-6);
    assert_eq!(rt.ambient, None);
    // Waking right at 0.20 * period resumes continuous scrolling with no spin.
    let due = rt.wake_deadline().unwrap();
    assert!(rt.frame(due - rt.clock), "wakes promptly into moving segment at 0.20 * period");
    assert_eq!(rt.wake_deadline(), None);
    // Wrapping back to period (7.5 s) re-enters the dwell sleep.
    assert!(!rt.frame(7.5 - rt.clock), "wrapping into [0.0, 0.20) sleeps again");
    assert!((rt.wake_deadline().unwrap() - (7.5 + end_lead)).abs() < 1e-6);

    // 2. Paced 30 Hz leading dwell sleeps straight to 1.5 s (NOT 1/30 s!), then paces at 30 Hz.
    let mut paced = Runtime::new(
        S { stops: LEAD, period: 7.5, fps: 30.0, time_scale: 1.0, node_scale: 1.0 },
        view,
        (200.0, 40.0),
        Env::new(true, 1.0),
    );
    assert!(!paced.frame(0.0));
    assert!((paced.wake_deadline().unwrap() - end_lead).abs() < 1e-6);
    let due = paced.wake_deadline().unwrap();
    assert!(!paced.frame(due - paced.clock));
    assert!((paced.wake_deadline().unwrap() - (due + 1.0 / 30.0)).abs() < 1e-6);
    assert!((paced.ambient.unwrap() - (1.0 / 30.0) as f32).abs() < 1e-7);

    // 3. Window time_scale=0.5 and node_time_scale=2.0 cancel to 1.0× wall dwell.
    let mut scaled = Runtime::new(
        S { stops: LEAD, period: 10.0, fps: 0.0, time_scale: 0.5, node_scale: 2.0 },
        view,
        (200.0, 40.0),
        Env::new(true, 1.0),
    );
    assert!(!scaled.frame(0.0));
    assert!((scaled.wake_deadline().unwrap() - f64::from(0.20f32) * 10.0).abs() < 1e-6);

    // Half window speed doubles wall dwell time.
    let mut slow = Runtime::new(
        S { stops: LEAD, period: 10.0, fps: 0.0, time_scale: 0.5, node_scale: 1.0 },
        view,
        (200.0, 40.0),
        Env::new(true, 1.0),
    );
    assert!(!slow.frame(0.0));
    assert!((slow.wake_deadline().unwrap() - f64::from(0.20f32) * 20.0).abs() < 1e-6);

    // 4. Mid-cycle flat shelf [0.40, 0.60] on period 5.0 s sleeps from 2.0 s to 3.0 s.
    let mut mid = Runtime::new(
        S { stops: MID, period: 5.0, fps: 0.0, time_scale: 1.0, node_scale: 1.0 },
        view,
        (200.0, 40.0),
        Env::new(true, 1.0),
    );
    assert!(mid.frame(0.0), "starts on ramp");
    assert!(!mid.frame(f64::from(0.40f32) * 5.0), "sleeps upon entering mid-cycle shelf");
    assert!((mid.wake_deadline().unwrap() - f64::from(0.60f32) * 5.0).abs() < 1e-6);
    let mid_due = mid.wake_deadline().unwrap();
    assert!(mid.frame(mid_due - mid.clock), "exits mid-cycle shelf into ramp");

    // 5. Wrap-around flat shelf [0.80, 1.0] -> [0.0, 0.20] sleeps across wrap in one wake.
    let mut wrap = Runtime::new(
        S { stops: WRAP, period: 10.0, fps: 0.0, time_scale: 1.0, node_scale: 1.0 },
        view,
        (200.0, 40.0),
        Env::new(true, 1.0),
    );
    assert!(!wrap.frame(0.0));
    assert!(wrap.frame(5.0), "mid ramp at t=5s");
    assert!(!wrap.frame(3.5), "t=8.5s enters tail dwell");
    let expected_wake = 10.0 + f64::from(0.20f32) * 10.0;
    assert!((wrap.wake_deadline().unwrap() - expected_wake).abs() < 1e-5);
}

#[test]
fn marquee_loop_step_matches_ordinary_paint_bit_for_bit_and_preserves_clip_fade() {
    fn marquee_view(_: &(), _: &mut Cx<()>) -> El {
        let font = TextStyle::new(13.0, 400.0);
        // Period 10 s, moves -200 pt across 10 s (-20 pt/s = -40 px/s at 2× scale).
        let spec = LoopSpec::slide(10.0, [0.0, 0.0], [-0.5, 0.0])
            .easing(Easing::LINEAR)
            .fps(30.0);
        let strip = row()
            .key("strip")
            .w(400.0)
            .h(24.0)
            .gap(16.0)
            .center_y()
            .looping(spec)
            .child(el().size(12.0, 12.0).fill(Color { r: 0.2, g: 0.8, b: 0.5, a: 1.0 }))
            .child(text("Now Playing — Wayland Bar Marquee").font(font).color(Color::WHITE))
            .child(el().size(12.0, 12.0).fill(Color { r: 0.9, g: 0.4, b: 0.2, a: 1.0 }))
            .child(text("Now Playing — Wayland Bar Marquee").font(font).color(Color::WHITE));
        el().size(480.0, 48.0).child(
            el().key("vp")
                .absolute(40.0, 12.0)
                .size(220.0, 24.0)
                .clip_fade(14.0, 0.0, 14.0, 0.0)
                .child(strip),
        )
    }

    for scale in [1.0f32, 2.0] {
        let mut stepped = Runtime::new((), marquee_view, (480.0, 48.0), Env::new(true, scale));
        let mut ordinary = Runtime::new((), marquee_view, (480.0, 48.0), Env::new(true, scale));
        stepped.wall_start = Some(crate::time::now());
        assert!(!stepped.frame(0.0));
        assert!(!ordinary.frame(0.0));
        assert_eq!(inst_bytes(&stepped.instances), inst_bytes(&ordinary.instances));

        let initial_clips: Vec<([f32; 4], [u32; 4])> = stepped
            .instances
            .iter()
            .map(|q| (q.clip, q.fade))
            .collect();
        assert!(stepped.instances.iter().any(|q| q.params[1] == KIND_GLYPH));
        assert!(stepped.instances.iter().any(|q| q.params[1] == KIND_RECT));
        assert!(initial_clips.iter().any(|(_, fade)| fade[0] != 0 || fade[1] != 0), "clip_fade active");

        let dt = 1.0 / 30.0;
        let mut took_step = 0usize;
        let mut moved_step = 0usize;
        for f in 1..=60 {
            let due = stepped.wake_deadline().expect("paced marquee wake armed");
            stepped.wall_start = Some(crate::time::now() - std::time::Duration::from_secs_f64(due + 1e-4));
            let res = stepped.core_mut().loop_step(dt);
            match res {
                Ok(patched) => {
                    took_step += 1;
                    if !patched.is_empty() {
                        moved_step += 1;
                    }
                    let ord_dt = (stepped.t - ordinary.t).max(0.0);
                    assert!(!ordinary.frame(ord_dt));
                    // Stationary outer clip and soft-fade words must stay untouched.
                    for q in &stepped.instances {
                        assert_eq!(q.clip, initial_clips[0].0, "scale {scale} frame {f}: outer clip changed");
                    }
                    assert_eq!(
                        inst_bytes(&stepped.instances),
                        inst_bytes(&ordinary.instances),
                        "scale {scale} frame {f}: marquee loop_step must match ordinary paint bit-for-bit"
                    );
                }
                Err(_) => {
                    stepped.wall_start = None;
                    assert!(!stepped.frame(dt));
                    let ord_dt = (stepped.t - ordinary.t).max(0.0);
                    assert!(!ordinary.frame(ord_dt));
                    assert_eq!(
                        inst_bytes(&stepped.instances),
                        inst_bytes(&ordinary.instances),
                        "scale {scale} frame {f}: fallback ordinary frame must match"
                    );
                }
            }
        }
        assert!(took_step >= 10, "scale {scale}: expected >=10 marquee loop_step hits, got {took_step}");
        assert!(moved_step >= 4, "scale {scale}: expected >=4 translating loop_step hits, got {moved_step}");
    }
}

#[test]
fn marquee_subpixel_tick_and_checked_parity_and_paint_keep_wrap() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        // Moves -100 pt over 10 s (-10 px/s at 1×). At 1/120 s (0.083 px/tick) multiple consecutive
        // frames share the same whole pixel (`patched.is_empty()`).
        let spec = LoopSpec::slide(10.0, [0.0, 0.0], [-0.5, 0.0]).easing(Easing::LINEAR);
        el().size(300.0, 40.0).child(
            el().absolute(30.0, 8.0).size(180.0, 24.0).clip_fade(10.0, 0.0, 10.0, 0.0).child(
                row()
                    .w(200.0)
                    .h(24.0)
                    .looping(spec)
                    .child(el().absolute(20.0, 4.0).size(40.0, 16.0).fill(Color::WHITE))
                    .child(el().absolute(80.0, 4.0).size(40.0, 16.0).fill(Color::WHITE)),
            ),
        )
    }

    // 1. Sub-pixel tick produces zero patched indices and still takes loop_step.
    let mut rt = Runtime::new((), view, (300.0, 40.0), Env::new(true, 1.0));
    rt.wall_start = Some(crate::time::now());
    rt.core_mut().set_paint_keep_force_copy(true);
    assert!(rt.frame(0.0));
    let painted_x0 = rt.instances[0].rect[0];

    rt.wall_start = Some(crate::time::now() - std::time::Duration::from_secs_f64(0.01));
    let noop = rt.core_mut().loop_step(0.01).expect("sub-pixel tick takes loop_step");
    assert!(noop.is_empty(), "unchanged integer pixel must patch 0 instances");

    // Advance by 0.20 s -> -2.0 px delta (step in small MAX_GAP chunks).
    for step in 1..=20 {
        let elapsed = 0.01 + step as f64 * 0.01;
        rt.wall_start = Some(crate::time::now() - std::time::Duration::from_secs_f64(elapsed));
        let patched = rt.core_mut().loop_step(0.01).expect("steady marquee step");
        assert!(patched.len() <= rt.instances.len());
    }
    assert_eq!(rt.instances[0].rect[0], painted_x0 - 2.0, "exact -2 px shift in place");

    // 2. Wrap back to exact t = 10.0 s (ox = 0.0) with PaintKeep force_copy on:
    //    must NOT copy the stale -2 px shifted instances!
    rt.wall_start = None;
    let dt_wrap = 10.0 - rt.t;
    assert!(rt.frame(dt_wrap));
    assert_eq!(
        rt.instances[0].rect[0], painted_x0,
        "PaintKeep must not copy stale loop_step-shifted instances after wrap"
    );

    // 3. `loop_step_checked` reports 0 differing instances and 0.0 worst delta.
    let mut chk = Runtime::new((), view, (300.0, 40.0), Env::new(true, 1.0));
    assert!(chk.frame(0.0));
    let res = chk.core_mut().loop_step_checked(0.1);
    assert_eq!(res, Err("checked against an ordinary frame"));
    assert!(chk.frame(0.1));
    assert_eq!(chk.core_mut().loop_checked(), Some((0, 0.0)));
}

#[test]
fn marquee_loop_step_falls_back_on_entering_piecewise_dwell() {
    const CURVE: &[[f32; 2]] = &[[0.0, 0.0], [0.40, 0.5], [0.60, 0.5], [1.0, 1.0]];
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let spec = LoopSpec::slide(5.0, [0.0, 0.0], [-0.5, 0.0]).easing(Easing::Piecewise(CURVE));
        el().size(300.0, 40.0).child(
            el().absolute(30.0, 8.0).size(180.0, 24.0).clip_fade(8.0, 0.0, 8.0, 0.0).child(
                el().w(200.0).h(24.0).looping(spec)
                    .child(el().absolute(40.0, 4.0).size(40.0, 16.0).fill(Color::WHITE)),
            ),
        )
    }

    let mut rt = Runtime::new((), view, (300.0, 40.0), Env::new(true, 1.0));
    assert!(rt.frame(0.0));
    assert!(rt.frame(1.98));

    // Stepping 0.05 s crosses 2.0 s (phase 0.40) into the flat shelf [0.40, 0.60].
    rt.wall_start = Some(crate::time::now() - std::time::Duration::from_secs_f64(2.03));
    assert_eq!(rt.core_mut().loop_step(0.05), Err("a slide dwelling"));
    // Ordinary frame arms the single quiet timer wake at the end of the flat shelf (0.60 * 5.0 = 3.0 s).
    rt.wall_start = None;
    assert!(!rt.frame(0.05));
    let remaining_wake = rt.wake_deadline().expect("dwell wake armed") - rt.clock;
    let remaining_anim = f64::from(0.60f32) * 5.0 - rt.t;
    assert!((remaining_wake - remaining_anim).abs() < 1e-5, "wake rem {remaining_wake} != anim rem {remaining_anim}");
}

#[test]
fn marquee_rejects_ineligible_subtrees_and_falls_back_cleanly() {
    #[derive(Clone, Copy)]
    enum Case {
        Vertical,
        BackdropBlur,
        RotatedAncestor,
        ScaledAncestor,
        RoundedClipAncestor,
        HitChild,
        NestedLoop,
        NestedClip,
        NoClipAncestor,
    }
    fn view(case: &Case, _: &mut Cx<Case>) -> El {
        let slide = match case {
            Case::Vertical => LoopSpec::slide(4.0, [0.0, 0.0], [0.0, -0.5]).easing(Easing::LINEAR),
            _ => LoopSpec::slide(4.0, [0.0, 0.0], [-0.5, 0.0]).easing(Easing::LINEAR),
        };
        let mut child = el().absolute(20.0, 4.0).size(40.0, 16.0).fill(Color::WHITE);
        child = match case {
            Case::BackdropBlur => child.backdrop_blur(4.0),
            Case::HitChild => child.hit(),
            Case::NestedLoop => child.looping(LoopSpec::rotation(1.0)),
            Case::NestedClip => child.clip_soft(0.0),
            _ => child,
        };
        let strip = el().w(200.0).h(24.0).looping(slide).child(child);
        let mut vp = el().absolute(30.0, 8.0).size(180.0, 24.0);
        vp = match case {
            Case::NoClipAncestor => vp,
            Case::RoundedClipAncestor => vp.clip_soft(0.0).clip_rounded(8.0),
            _ => vp.clip_fade(8.0, 0.0, 8.0, 0.0),
        };
        let mut wrap = el().size(300.0, 80.0).child(vp.child(strip));
        wrap = match case {
            Case::RotatedAncestor => wrap.rotate(0.2),
            Case::ScaledAncestor => wrap.scale(1.5),
            _ => wrap,
        };
        el().size(300.0, 80.0).child(wrap)
    }

    for (label, case) in [
        ("vertical", Case::Vertical),
        ("backdrop_blur", Case::BackdropBlur),
        ("rotated_ancestor", Case::RotatedAncestor),
        ("scaled_ancestor", Case::ScaledAncestor),
        ("rounded_clip", Case::RoundedClipAncestor),
        ("hit_child", Case::HitChild),
        ("nested_loop", Case::NestedLoop),
        ("nested_clip", Case::NestedClip),
        ("no_clip", Case::NoClipAncestor),
    ] {
        let mut rt = Runtime::new(case, view, (300.0, 80.0), Env::new(true, 1.0));
        let start = crate::time::now();
        rt.wall_start = Some(start);
        assert!(rt.frame(0.0), "{label}: initial frame active");
        rt.wall_start = Some(start - std::time::Duration::from_secs_f64(0.05));
        assert!(rt.core_mut().loop_step(0.05).is_err(), "{label}: must reject marquee fast path");
        assert!(rt.frame(0.05), "{label}: fallback ordinary paint succeeds");
    }
}