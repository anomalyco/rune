//! Deterministic unit tests for `LoopSpec::slide` `.fps()` pacing, flat `Easing::Piecewise`
//! dwell sleep, and the translating marquee `CyclePaint::loop_step` fast path (`#4316`).

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use crate::render::Instance;
use crate::{Color, Cx, Easing, El, Env, LoopSpec, Runtime, TextStyle, Tx, el, row, text};

fn inst_bytes(instances: &[Instance]) -> &[u8] {
    bytemuck::cast_slice(instances)
}

#[test]
fn el_and_tx_sizes_unchanged() {
    assert_eq!(std::mem::size_of::<El>(), 160);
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
            if due > 1.0 + 1e-6 {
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
        assert!(stepped.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Glyph)));
        assert!(stepped.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Rect)));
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

#[test]
fn marquee_rejects_anchored_overlays_scaled_descendants_decorated_text_and_hardening_cases() {
    #[derive(Clone, Copy)]
    enum Case {
        AnchoredToChild,
        AnchoredBoundaryInMarquee,
        ScaledDescendant,
        UnderlinedSpan,
        BgSpan,
        StrikethroughText,
        ImeCursor,
        WindowDrag,
        PixelsLeaf,
    }
    fn view(case: &Case, _: &mut Cx<Case>) -> El {
        let slide = LoopSpec::slide(4.0, [0.0, 0.0], [-0.5, 0.0]).easing(Easing::LINEAR);
        let target = el().key("mq-target").absolute(20.0, 4.0).size(40.0, 16.0).fill(Color::WHITE);
        let child = match case {
            Case::ScaledDescendant => target.scale(1.5),
            Case::UnderlinedSpan => text("Hello world")
                .color(Color::WHITE)
                .spans(vec![crate::Span { start: 0, end: 5, underline: Some(Color::WHITE), ..Default::default() }]),
            Case::BgSpan => text("Hello world")
                .color(Color::WHITE)
                .spans(vec![crate::Span { start: 0, end: 5, bg: Some(Color::BLACK), ..Default::default() }]),
            Case::StrikethroughText => text("Hello world").color(Color::WHITE).strikes([(0, 5, None)]),
            Case::ImeCursor => target.ime_cursor(),
            Case::WindowDrag => target.window_drag(),
            Case::PixelsLeaf => {
                let px = crate::Pixels::new();
                el().absolute(20.0, 4.0).size(16.0, 16.0).pixels(&px)
            }
            Case::AnchoredToChild | Case::AnchoredBoundaryInMarquee => target,
        };
        let strip = el().w(200.0).h(24.0).looping(slide).child(child);
        let vp = el().absolute(30.0, 24.0).size(180.0, 24.0).clip_fade(8.0, 0.0, 8.0, 0.0).child(strip);
        let mut root = el().key("outer-ref").size(300.0, 100.0).child(vp);
        match case {
            Case::AnchoredToChild => {
                root = root.child(
                    el().key("tip")
                        .size(20.0, 10.0)
                        .fill(Color::WHITE)
                        .anchored("mq-target", crate::Side::Top, crate::Align::Center, 4.0),
                );
            }
            Case::AnchoredBoundaryInMarquee => {
                root = root.child(
                    el().key("tip")
                        .size(20.0, 10.0)
                        .fill(Color::WHITE)
                        .anchored("outer-ref", crate::Side::Top, crate::Align::Center, 4.0)
                        .anchored_in("mq-target"),
                );
            }
            _ => {}
        }
        root
    }

    for (label, case, expect_msg) in [
        ("anchored_to_child", Case::AnchoredToChild, Some("a marquee holds an anchor")),
        ("anchored_boundary", Case::AnchoredBoundaryInMarquee, Some("a marquee holds an anchor")),
        ("scaled_descendant", Case::ScaledDescendant, Some("a marquee over nested transforms")),
        ("underlined_span", Case::UnderlinedSpan, Some("a marquee over dynamic or clipped text")),
        ("bg_span", Case::BgSpan, Some("a marquee over dynamic or clipped text")),
        ("strikethrough_text", Case::StrikethroughText, Some("a marquee over dynamic or clipped text")),
        ("ime_cursor", Case::ImeCursor, Some("a marquee over input")),
        ("window_drag", Case::WindowDrag, Some("a marquee over input")),
        ("pixels_leaf", Case::PixelsLeaf, Some("a marquee over unsupported layer or surface")),
    ] {
        let mut rt = Runtime::new(case, view, (300.0, 100.0), Env::new(true, 1.0));
        rt.wall_start = Some(crate::time::now());
        assert!(rt.frame(0.0), "{label}: initial frame active");
        let tip_x0 = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("tip")).map(|e| e.rect[0]);
        rt.wall_start = Some(crate::time::now() - std::time::Duration::from_secs_f64(0.1));
        let err = rt.core_mut().loop_step(0.1).expect_err(label);
        if let Some(want) = expect_msg {
            assert_eq!(err, want, "{label}: unexpected refusal reason");
        }
        rt.wall_start = None;
        assert!(rt.frame(0.1), "{label}: fallback ordinary paint succeeds");
        if matches!(case, Case::AnchoredToChild) {
            let tip_x1 = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("tip")).unwrap().rect[0];
            assert!(tip_x1 < tip_x0.unwrap(), "overlay anchored to marquee child must move instead of freezing");
        }
    }
}

#[test]
fn framed_viewport_marquee_crossing_center_matches_ordinary_paint_at_fractional_dpi() {
    // Viewport with `.fill(...)` installs `pcold.snap_parent` on its child. Sliding a centered-size
    // bar across the viewport's exact horizontal center at fractional DPI (1.25×, 1.5×, 1.75×)
    // must match ordinary paint bit-for-bit with no ±1 px width/edge jump.
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let spec = LoopSpec::slide(2.0, [-0.5, 0.0], [1.5, 0.0]).easing(Easing::LINEAR);
        el().size(200.0, 60.0).child(
            el().absolute(15.0, 12.0)
                .size(100.0, 24.0)
                .fill(Color { r: 0.1, g: 0.1, b: 0.14, a: 1.0 })
                .clip_soft(0.0)
                .child(el().absolute(10.0, 4.0).size(40.0, 16.0).fill(Color::WHITE).looping(spec)),
        )
    }

    for scale in [1.25f32, 1.5, 1.75] {
        let mut rt = Runtime::new((), view, (200.0, 60.0), Env::new(true, scale));
        assert!(rt.frame(0.0));
        let bar_w0 = rt.instances.last().unwrap().rect[2];
        let mut checked = 0usize;
        let dt = 1.0 / 60.0;
        for f in 1..=90 {
            let res = rt.core_mut().loop_step_checked(dt);
            assert!(rt.frame(dt));
            if res == Err("checked against an ordinary frame") {
                assert_eq!(
                    rt.core_mut().loop_checked(),
                    Some((0, 0.0)),
                    "scale {scale} frame {f}: framed viewport marquee diverged from ordinary paint"
                );
                checked += 1;
            }
            if rt.instances.len() == 2 {
                assert_eq!(
                    rt.instances[1].rect[2], bar_w0,
                    "scale {scale} frame {f}: marquee bar width jumped crossing framed viewport center"
                );
            }
        }
        assert!(checked >= 30, "scale {scale}: expected >=30 checked marquee steps, got {checked}");
    }
}

#[test]
fn marquee_exact_dx_clip_edge_crossing_matches_ordinary_paint_bit_for_bit() {
    // Place a child box just outside `clip[2] + 2 px` so its unsnapped `exact_dx` crosses the
    // `build.rs` ±2 px `snaps` threshold before snapped `total_dx` does at fractional offset.
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let spec = LoopSpec::slide(10.0, [0.0, 0.0], [-0.5, 0.0]).easing(Easing::LINEAR);
        el().size(300.0, 40.0).child(
            el().absolute(20.0, 8.0)
                .size(100.0, 24.0)
                .clip_soft(0.0)
                .child(
                    row()
                        .w(200.0)
                        .h(24.0)
                        .looping(spec)
                        .child(el().absolute(10.0, 4.0).size(30.0, 16.0).fill(Color::WHITE))
                        .child(el().absolute(102.4, 4.0).size(20.0, 16.0).fill(Color::WHITE)),
                ),
        )
    }

    let mut stepped = Runtime::new((), view, (300.0, 40.0), Env::new(true, 1.0));
    let mut ordinary = Runtime::new((), view, (300.0, 40.0), Env::new(true, 1.0));
    assert!(stepped.frame(0.0));
    assert!(ordinary.frame(0.0));
    let dt = 0.025; // -0.25 px per tick
    for f in 1..=30 {
        let res = stepped.core_mut().loop_step_checked(dt);
        assert!(stepped.frame(dt));
        assert!(ordinary.frame(dt));
        if res == Err("checked against an ordinary frame") {
            assert_eq!(
                stepped.core_mut().loop_checked(),
                Some((0, 0.0)),
                "frame {f}: exact_dx clip-edge crossing diverged"
            );
        }
        assert_eq!(inst_bytes(&stepped.instances), inst_bytes(&ordinary.instances), "frame {f}");
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn arm_loop_rebuilds_loop_units_so_overlapping_cycle_does_not_erase_moved_marquee() {
    use crate::render::{Gpu, KeptDraw, OFFSCREEN_FORMAT, Renderer};

    let Some(gpu) = Gpu::test_headless() else { return };
    const STOPS: &[(f32, f32)] = &[(0.0, 0.25), (0.5, 0.85), (1.0, 0.25)];
    // Marquee box (20x20) slides RIGHT at +20 px/s from x=10..30 to x=30..50, overlapping the
    // semi-transparent OpacityCycle badge at x=40..56 (which is disjoint on Frame 1!).
    fn view(_: &u8, _: &mut Cx<u8>) -> El {
        let slide = LoopSpec::slide(2.0, [0.0, 0.0], [2.0, 0.0]).easing(Easing::LINEAR);
        el().w_full()
            .h_full()
            .fill(Color { r: 0.08, g: 0.1, b: 0.14, a: 1.0 })
            .child(
                el().absolute(10.0, 12.0)
                    .size(100.0, 24.0)
                    .clip_soft(0.0)
                    .child(
                        el().size(20.0, 20.0)
                            .fill(Color { r: 0.15, g: 0.85, b: 0.45, a: 1.0 })
                            .looping(slide),
                    ),
            )
            .child(
                el().key("badge")
                    .absolute(40.0, 14.0)
                    .size(16.0, 16.0)
                    .fill(Color { r: 0.95, g: 0.3, b: 0.2, a: 0.6 })
                    .a11y_hidden()
                    .cycle(crate::Cycle {
                        period: 1.0,
                        phase: 0.0,
                        stops: STOPS,
                        still: 0.5,
                        fps: crate::Cycle::DISPLAY_RATE,
                    }),
            )
    }

    let size = (128u32, 48u32);
    let render_whole = |rt: &mut Runtime<u8>, copy_dst: bool| -> Vec<u8> {
        let mut fresh = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_SRC
            | if copy_dst { rune_gpu::TextureUsages::COPY_DST } else { rune_gpu::TextureUsages::empty() };
        let tex = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("mq-whole"),
            size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: OFFSCREEN_FORMAT,
            usage,
            view_formats: &[],
        });
        let tv = tex.create_view(&Default::default());
        let rb = rune_staging::Readback::new(&gpu.device, "mq-whole-rb", size.0, size.1, 4);
        let clear = rt.clear_color();
        fresh.set_fade_stops(rt.fade_stops());
        fresh.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        fresh.draw_timed(&mut enc, &tv, clear, None);
        rb.copy_from(&mut enc, &tex);
        fresh.submit(&gpu.queue, enc);
        rb.read(&gpu.device)
    };

    for copy_dst in [true, false] {
        let mut rt = Runtime::new(0u8, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
        rt.wall_start = Some(crate::time::now());
        assert!(rt.frame(0.0));
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);

        let draw = |renderer: &mut Renderer, rt: &mut Runtime<u8>, looped: Option<&Vec<u32>>| {
            let usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT
                | rune_gpu::TextureUsages::COPY_SRC
                | if copy_dst { rune_gpu::TextureUsages::COPY_DST } else { rune_gpu::TextureUsages::empty() };
            let tex = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
                label: Some("mq-loop"),
                size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: rune_gpu::TextureDimension::D2,
                format: OFFSCREEN_FORMAT,
                usage,
                view_formats: &[],
            });
            let tv = tex.create_view(&Default::default());
            let rb = rune_staging::Readback::new(&gpu.device, "mq-loop-rb", size.0, size.1, 4);
            let clear = rt.clear_color();
            renderer.set_fade_stops(rt.fade_stops());
            renderer.next_instances(rt.core().paint_count(), looped.cloned(), &rt.instances);
            let mut is_armed = false;
            if let Some(p) = looped {
                let armed = renderer.arm_loop(
                    &gpu.device, &gpu.queue, rt.core().paint_count(), &rt.instances, p,
                    clear, size, OFFSCREEN_FORMAT, copy_dst,
                );
                assert!(armed.is_ok(), "arm_loop failed (copy_dst={copy_dst}): {armed:?}");
                is_armed = true;
            }
            renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            if !(is_armed && renderer.draw_armed(&mut enc, &tv)) {
                renderer.draw_timed(&mut enc, &tv, clear, None);
            }
            let drawn = renderer.damage_drawn();
            rb.copy_from(&mut enc, &tex);
            renderer.submit(&gpu.queue, enc);
            (rb.read(&gpu.device), drawn)
        };

        // Frame 1: ordinary frame seeds `held_instances` with marquee at x=10..30 (disjoint from badge x=40..56).
        let (_, d1) = draw(&mut renderer, &mut rt, None);
        assert!(d1.is_err());

        // Advance marquee +20 px to x=30..50 (now overlapping badge at x=40..56!).
        let mut elapsed = 0.0;
        for step in 1..=20 {
            let dt = 0.05;
            elapsed += dt;
            rt.wall_start = Some(crate::time::now() - std::time::Duration::from_secs_f64(elapsed));
            let p = rt.core_mut().loop_step(dt).expect("marquee + cycle loop_step");
            let (_, d) = draw(&mut renderer, &mut rt, Some(&p));
            if step <= 2 {
                assert_eq!(d, Ok(KeptDraw::Whole));
            } else {
                assert_eq!(d, Ok(KeptDraw::Partial));
            }
        }
        let mq_x_before = rt.instances[1].rect[0];
        assert_eq!(mq_x_before, 30.0, "marquee moved from x=10 to x=30 overlapping badge x=40..56");

        // Sub-pixel tick (`dt = 0.005 s` -> +0.1 px): marquee stays at x=30 (`step_dx == 0`, NOT in
        // `patched`), while the overlapping cycle badge DOES change opacity and is in `patched`.
        // Stale Frame-1 `loop_units` would miss the marquee at x=30..50 and erase a hole in it!
        let dt_sub = 0.005;
        elapsed += dt_sub;
        rt.wall_start = Some(crate::time::now() - std::time::Duration::from_secs_f64(elapsed));
        let p_sub = rt.core_mut().loop_step(dt_sub).expect("sub-pixel marquee + cycle loop_step");
        assert_eq!(rt.instances[1].rect[0], mq_x_before, "marquee stayed on same integer pixel");
        assert!(!p_sub.contains(&1), "marquee index must NOT be in patched on step_dx == 0");
        assert!(p_sub.contains(&2), "overlapping cycle badge must be in patched");

        let (px_sub, d_sub) = draw(&mut renderer, &mut rt, Some(&p_sub));
        assert_eq!(d_sub, Ok(KeptDraw::Partial));
        let whole_sub = render_whole(&mut rt, copy_dst);
        assert_eq!(
            px_sub, whole_sub,
            "copy_dst={copy_dst}: overlapping cycle tick erased moved marquee pixels (stale loop_units)"
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn counter_slide_short_label_sweeps_via_loop_step_with_parity_and_long_text_stays_culled() {
    struct SheenSt {
        label: String,
        text_w: f32,
    }
    fn sheen_view(s: &SheenSt, _: &mut Cx<SheenSt>) -> El {
        let font = TextStyle::new(13.0, 400.0);
        // Narrow 60 pt sheen sweeps +120 pt across the stationary text (`60 * 2.0 == 120 pt`);
        // counter child of width `text_w` slides `-120 / text_w` so net content motion is 0.
        let band = LoopSpec::slide(1.0, [0.0, 0.0], [2.0, 0.0]).easing(Easing::LINEAR);
        let counter =
            LoopSpec::slide(1.0, [0.0, 0.0], [-120.0 / s.text_w, 0.0]).easing(Easing::LINEAR);
        el().size(320.0, 48.0).child(
            el().absolute(20.0, 12.0)
                .size(60.0, 24.0)
                .clip_fade(14.0, 0.0, 14.0, 0.0)
                .looping(band)
                .child(
                    el().absolute(0.0, 0.0)
                        .size(s.text_w, 24.0)
                        .looping(counter)
                        .child(
                            text(s.label.clone())
                                .font(font)
                                .color(Color::WHITE)
                                .w(s.text_w)
                                .nowrap(),
                        ),
                ),
        )
    }

    // 1. Short label (<= 128 glyphs): full sheen sweep succeeds on every `loop_step` across both
    //    initial TextQuads miss and cached hits with bit-exact `RUNE_LOOP_CHECK` parity.
    let short_label = "Thinking through the next step in the plan...".to_owned();
    for scale in [1.0f32, 1.5] {
        let make = || {
            let mut rt = Runtime::new(
                SheenSt {
                    label: short_label.clone(),
                    text_w: 240.0,
                },
                sheen_view,
                (320.0, 48.0),
                Env::new(true, scale),
            );
            rt.set_system_reduced_motion(false);
            rt.frame(0.0);
            rt
        };
        let (mut fast, mut checked) = (make(), make());
        fast.wall_start = Some(crate::time::now());
        let paints0 = fast.core().paint_count();
        let initial_glyphs = fast
            .instances
            .iter()
            .filter(|q| q.kind() == Some(crate::render::Kind::Glyph))
            .count();
        assert!(
            initial_glyphs >= 30,
            "scale={scale}: short counter-slide label must emit all visible outer-clipped glyphs (got {initial_glyphs})"
        );
        for q in fast.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Glyph)) {
            assert!(
                q.clip[2] - q.clip[0] <= 60.0 * scale + 1.0,
                "scale={scale}: emitted glyph must still carry the narrow moving sheen clip: {:?}",
                q.clip
            );
        }

        let dt = 0.045;
        for step in 1..=20 {
            let patched = fast.core_mut().loop_step(dt).unwrap_or_else(|why| {
                panic!("scale={scale} step={step}: short counter-slide must not refuse loop_step: {why}")
            });
            assert!(!patched.is_empty());

            // Bit-exact `RUNE_LOOP_CHECK` parity at the exact same instant (exercises TextQuads
            // hit path on step >= 1 as `checked.frame(dt)` runs ordinary paint every step).
            assert_eq!(
                checked.core_mut().loop_step_checked(dt),
                Err("checked against an ordinary frame"),
                "scale={scale} step={step}: loop_step_checked must accept short counter-slide"
            );
            checked.frame(dt);
            assert_eq!(
                checked.core_mut().loop_checked(),
                Some((0, 0.0)),
                "scale={scale} step={step}: short counter-slide loop_step must match ordinary paint bit-for-bit"
            );
        }
        assert_eq!(
            fast.core().paint_count(),
            paints0,
            "scale={scale}: full sheen sweep must not trigger ordinary paints"
        );
    }

    // 2. Long text (> 128 glyphs): stays safely culled against the narrow moving sheen clip.
    let long_label = "abcdefghij".repeat(20);
    let mut long_rt = Runtime::new(
        SheenSt {
            label: long_label,
            text_w: 1600.0,
        },
        sheen_view,
        (320.0, 48.0),
        Env::new(true, 1.0),
    );
    long_rt.set_system_reduced_motion(false);
    long_rt.frame(0.0);
    let long_glyphs = long_rt
        .instances
        .iter()
        .filter(|q| q.kind() == Some(crate::render::Kind::Glyph))
        .count();
    assert!(
        long_glyphs > 0 && long_glyphs < 100,
        "long (> 128 glyph) counter-slide text must remain culled against the narrow sheen (got {long_glyphs})"
    );
    long_rt.wall_start = Some(crate::time::now());
    assert_eq!(
        long_rt.core_mut().loop_step(0.1),
        Err("a slide shows or hides something"),
        "long (> 128 glyph) counter-slide text must still refuse when glyphs cross the sheen edge"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn counter_slide_rejects_truncated_and_elided_text_without_unclipping() {
    fn trunc_sheen_view(use_fade: &bool, _: &mut Cx<bool>) -> El {
        let font = TextStyle::new(13.0, 400.0);
        let band = LoopSpec::slide(1.0, [0.0, 0.0], [1.0, 0.0]).easing(Easing::LINEAR);
        let counter = LoopSpec::slide(1.0, [0.0, 0.0], [-0.5, 0.0]).easing(Easing::LINEAR);
        let mut lbl = text("A long label that must stay truncated inside its box")
            .font(font)
            .color(Color::WHITE)
            .w(80.0);
        lbl = if *use_fade { lbl.truncate_fade() } else { lbl.truncate() };
        el().size(320.0, 48.0).child(
            el().absolute(20.0, 12.0)
                .size(60.0, 24.0)
                .clip_fade(10.0, 0.0, 10.0, 0.0)
                .looping(band)
                .child(
                    el().absolute(0.0, 0.0)
                        .size(120.0, 24.0)
                        .looping(counter)
                        .child(lbl),
                ),
        )
    }

    for use_fade in [false, true] {
        let mut rt = Runtime::new(use_fade, trunc_sheen_view, (320.0, 48.0), Env::new(true, 1.0));
        rt.set_system_reduced_motion(false);
        rt.frame(0.0);
        assert_eq!(
            rt.core_mut().loop_step_checked(0.05),
            Err("a slide over input"),
            "use_fade={use_fade}: truncated/elided text inside counter-slide must be rejected by slide_fits"
        );
    }
}
