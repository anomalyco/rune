#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::time::Duration;

use super::*;
use crate::el::{El, col, el, icon, row, text};
use crate::{Align, Color, Cx, Env, Live, LiveText, Runtime, ScrollFade, ScrollSpec, Side, Spring, TextStyle, Tween};

static FAST_ARC: crate::Icon = crate::Icon {
    name: "cycle-fast-arc",
    view: 16.0,
    body: r#"<path d="M8 2A6 6 0 0 1 13.258 10.89" stroke="currentColor" stroke-width="2" stroke-linecap="round" fill="none"/>"#,
};

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn enable_virtual_loop_step<S: 'static>(rt: &mut Runtime<S>) {
    rt.set_system_reduced_motion(false);
    rt.wall_start = Some(crate::time::now());
}

fn assert_instances_byte_eq<S: 'static>(a: &Runtime<S>, b: &Runtime<S>, label: &str) {
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&a.instances),
        bytemuck::cast_slice::<Instance, u8>(&b.instances),
        "{label}: instances diverged from ordinary paint"
    );
}

#[test]
fn loop_step_patches_opacity_track_isolated_layer_bit_exact() {
    const DT: f64 = 1.0 / 60.0;
    fn view(op: &f32, _: &mut Cx<f32>) -> El {
        col().size(300.0, 200.0).child(
            row()
                .key("panel")
                .size(180.0, 60.0)
                .gap(8.0)
                .opacity(*op)
                .fill(rgb(0.15, 0.25, 0.45))
                .child(el().size(30.0, 30.0).fill(rgb(0.9, 0.3, 0.2)))
                .child(el().size(40.0, 30.0).fill(rgb(0.2, 0.8, 0.4))),
        )
    }

    let mut checked = Runtime::new(0.2f32, view, (300.0, 200.0), Env::new(true, 1.0));
    checked.set_system_reduced_motion(false);
    checked.frame(0.0);
    let tween = rune_motion::Curve::tween(0.4, rune_motion::Easing::LINEAR);
    checked.update(|op, tx| { *op = 1.0; tx.motion_curve(tween); });
    checked.frame(DT);
    assert!(checked.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Layer)), "mid-fade multi-child panel must isolate");

    let mut checked_hits = 0usize;
    let mut refused_at_settle = false;
    for step in 0..35 {
        let res = checked.core_mut().loop_step_checked(DT);
        checked.frame(DT);
        if res == Err("checked against an ordinary frame") {
            let diff = checked.core_mut().loop_checked().expect("loop_checked result");
            assert_eq!(diff, (0, 0.0), "step {step}: checked opacity layer must be bit-exact");
            checked_hits += 1;
        } else if checked_hits > 0 {
            refused_at_settle = true;
            break;
        }
    }
    assert!(checked_hits >= 15, "expected most intermediate tween frames on loop_step, got {checked_hits}");
    assert!(refused_at_settle, "settling frame reaching 1.0 must fall back to un-isolate KIND_LAYER");

    let mut fast = Runtime::new(0.2f32, view, (300.0, 200.0), Env::new(true, 1.0));
    let mut ref_rt = Runtime::new(0.2f32, view, (300.0, 200.0), Env::new(true, 1.0));
    enable_virtual_loop_step(&mut fast);
    ref_rt.set_system_reduced_motion(false);
    fast.frame(0.0);
    ref_rt.frame(0.0);
    fast.update(|op, tx| { *op = 1.0; tx.motion_curve(tween); });
    ref_rt.update(|op, tx| { *op = 1.0; tx.motion_curve(tween); });
    fast.frame(DT);
    ref_rt.frame(DT);
    let mut fast_steps = 0usize;
    for step in 0..35 {
        match fast.core_mut().loop_step(DT) {
            Ok(patched) => {
                assert_eq!(patched.len(), 1, "step {step}: isolated layer patches only its KIND_LAYER marker");
                fast_steps += 1;
            }
            Err(_) => { fast.frame(DT); }
        }
        ref_rt.frame(DT);
        assert_instances_byte_eq(&fast, &ref_rt, &format!("layer track step={step}"));
    }
    assert!(fast_steps >= 15, "expected real loop_step hits, got {fast_steps}");
    assert!(!fast.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Layer)), "settled frame must drop KIND_LAYER");
}

#[test]
fn loop_step_patches_opacity_track_leaf_rect_and_text_bit_exact() {
    const DT: f64 = 1.0 / 60.0;
    fn view(op: &f32, _: &mut Cx<f32>) -> El {
        col().size(300.0, 160.0).gap(8.0)
            .child(el().key("badge").size(90.0, 28.0).opacity(*op).fill(rgb(0.2, 0.5, 0.85)))
            .child(el().key("white").size(90.0, 28.0).opacity(*op).fill(Color::WHITE))
            .child(text("fading label").key("lbl").font(TextStyle::new(14.0, 400.0)).opacity(*op))
    }

    let mut rt = Runtime::new(0.25f32, view, (300.0, 160.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    let tween = rune_motion::Curve::tween(0.35, rune_motion::Easing::EASE_OUT);
    rt.update(|op, tx| { *op = 0.9; tx.motion_curve(tween); });
    rt.frame(DT);
    let mut hits = 0usize;
    for step in 0..25 {
        let res = rt.core_mut().loop_step_checked(DT);
        rt.frame(DT);
        if res == Err("checked against an ordinary frame") {
            let (differ, worst) = rt.core_mut().loop_checked().expect("checked diff");
            assert_eq!(differ, 0, "step {step}: leaf track mismatch (worst={worst})");
            hits += 1;
        }
    }
    assert!(hits >= 10, "expected leaf opacity track loop_step hits, got {hits}");
}

#[test]
fn loop_step_patches_opacity_track_alongside_rotation_loop() {
    const DT: f64 = 1.0 / 60.0;
    fn view(op: &f32, _: &mut Cx<f32>) -> El {
        row().size(240.0, 80.0).gap(12.0)
            .child(icon(&FAST_ARC, 20.0).color(Color::WHITE).looping(rune_motion::LoopSpec::rotation(1.0)))
            .child(el().key("box").size(60.0, 24.0).opacity(*op).fill(rgb(0.3, 0.7, 0.4)))
    }

    let mut rt = Runtime::new(0.2f32, view, (240.0, 80.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    let tween = rune_motion::Curve::tween(0.3, rune_motion::Easing::LINEAR);
    rt.update(|op, tx| { *op = 0.9; tx.motion_curve(tween); });
    rt.frame(DT);
    for step in 0..14 {
        assert_eq!(rt.core_mut().loop_step_checked(DT), Err("checked against an ordinary frame"), "step {step}");
        rt.frame(DT);
        assert_eq!(rt.core_mut().loop_checked(), Some((0, 0.0)), "step {step}: combined track+rotation exact");
    }
}

#[test]
fn loop_step_patches_live_linear_tween_and_smooth_spring_without_swallowing_wakes() {
    const DT: f64 = 1.0 / 60.0;

    // 1. Active `Tween::linear` opacity (`AnimSource::LIVE`, no external `wake.notify()`).
    struct TweenState {
        leaf: Tween<f32>,
        panel: Tween<f32>,
    }
    fn tween_view(s: &TweenState, _: &mut Cx<TweenState>) -> El {
        col().size(300.0, 160.0).gap(8.0)
            .child(el().key("leaf").size(100.0, 24.0).fill(rgb(0.25, 0.6, 0.9)).live_opacity(&s.leaf))
            .child(
                row().key("panel").size(140.0, 32.0).gap(6.0).fill(rgb(0.2, 0.25, 0.3)).live_opacity(&s.panel)
                    .child(el().size(20.0, 20.0).fill(rgb(0.9, 0.5, 0.2)))
                    .child(el().size(20.0, 20.0).fill(rgb(0.4, 0.9, 0.5))),
            )
    }
    let mk_tween = || TweenState {
        leaf: Tween::linear(0.2f32, 0.9f32, Duration::from_millis(400)),
        panel: Tween::linear(0.3f32, 0.95f32, Duration::from_millis(400)),
    };
    let mut checked = Runtime::new(mk_tween(), tween_view, (300.0, 160.0), Env::new(true, 1.0));
    checked.set_system_reduced_motion(false);
    checked.frame(0.0);
    assert_ne!(checked.motion.anim_sources() & AnimSource::LIVE, 0, "Tween::linear sets AnimSource::LIVE");
    let (mut tween_hits, mut fell_back) = (0usize, false);
    for step in 0..35 {
        let res = checked.core_mut().loop_step_checked(DT);
        checked.frame(DT);
        if res == Err("checked against an ordinary frame") {
            assert_eq!(checked.core_mut().loop_checked(), Some((0, 0.0)), "tween step {step}: must be bit-exact");
            tween_hits += 1;
        } else if tween_hits > 0 {
            fell_back = true;
            break;
        }
    }
    assert!(tween_hits >= 15, "expected Tween::linear intermediate frames on loop_step, got {tween_hits}");
    assert!(fell_back, "finishing Tween::linear must fall back to ordinary paint");

    // 2. External shared `live_wake().notify()` (e.g. `rune-spell` / LCD `render/variant.rs`)
    //    must refuse `loop_step` AND never be swallowed while a `Tween::linear` runs.
    let mut wake_rt = Runtime::new(mk_tween(), tween_view, (300.0, 160.0), Env::new(true, 1.0));
    enable_virtual_loop_step(&mut wake_rt);
    wake_rt.frame(0.0);
    wake_rt.core().live_wake().notify();
    assert!(wake_rt.core().frame.live.waker().visible_pending(), "external wake armed");
    assert_eq!(wake_rt.core_mut().loop_step(DT), Err("a live value"), "external wake must refuse loop_step");
    assert!(wake_rt.core().frame.live.waker().visible_pending(), "loop_step must NEVER swallow external wake");
    assert!(wake_rt.core().live_pending(), "live_pending must stay true after refusal");

    // 3. `Live::smooth` spring (`AnimSource::TRACKS`): retarget frame refuses without swallowing
    //    the wake, then intermediate spring frames take `loop_step` byte-identically.
    fn spring_view(l: &Live<f32>, _: &mut Cx<Live<f32>>) -> El {
        col().size(200.0, 100.0).child(
            el().key("sprung").size(100.0, 24.0).fill(rgb(0.7, 0.3, 0.6)).live_opacity(l.smooth(Spring::SMOOTH)),
        )
    }
    let mut fast = Runtime::new(Live::new(0.8f32), spring_view, (200.0, 100.0), Env::new(true, 1.0));
    let mut ref_rt = Runtime::new(Live::new(0.8f32), spring_view, (200.0, 100.0), Env::new(true, 1.0));
    enable_virtual_loop_step(&mut fast);
    ref_rt.set_system_reduced_motion(false);
    fast.frame(0.0);
    ref_rt.frame(0.0);
    fast.state.set(0.2);
    ref_rt.state.set(0.2);
    assert!(fast.core_mut().loop_step(DT).is_err(), "retargeting smoothed live must repaint");
    assert!(fast.core().live_pending(), "retarget live wake must stay armed");
    fast.frame(DT);
    ref_rt.frame(DT);
    let mut spring_hits = 0usize;
    for step in 0..20 {
        if fast.core_mut().loop_step(DT).is_ok() { spring_hits += 1; } else { fast.frame(DT); }
        ref_rt.frame(DT);
        assert_instances_byte_eq(&fast, &ref_rt, &format!("live spring step={step}"));
    }
    assert!(spring_hits >= 10, "expected smoothed live opacity spring frames on loop_step, got {spring_hits}");

    // 4. Unsmoothed direct `Live::set` refuses and preserves its wake (never swallowed).
    fn direct_view(l: &Live<f32>, _: &mut Cx<Live<f32>>) -> El {
        col().size(200.0, 100.0).child(el().size(60.0, 20.0).fill(rgb(0.2, 0.4, 0.8)).live_opacity(l))
    }
    let mut dir = Runtime::new(Live::new(0.5f32), direct_view, (200.0, 100.0), Env::new(true, 1.0));
    enable_virtual_loop_step(&mut dir);
    dir.frame(0.0);
    dir.state.set(0.3);
    assert!(dir.core_mut().loop_step(DT).is_err(), "unsmoothed direct Live::set takes ordinary frame");
    assert!(dir.core().live_pending(), "unsmoothed direct Live::set wake must stay armed");
}

#[test]
fn loop_step_patches_rigid_scroll_frames_bit_exact_including_fractional_dpi() {
    const DT: f64 = 1.0 / 120.0;
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col().w_full().pt(80.0).gap(12.0)
            .child(
                row().key("layer-card").size(260.0, 36.0).px(8.0).gap(6.0).opacity(0.6).fill(rgb(0.2, 0.3, 0.45))
                    .child(el().size(18.0, 18.0).fill(rgb(0.9, 0.4, 0.3)))
                    .child(col().w(60.0).clip_soft(0.0).child(el().size(48.0, 18.0).fill(rgb(0.3, 0.8, 0.5)))),
            )
            .child(
                el().key("round-card").size(260.0, 36.0).clip_rounded(8.0).fill(rgb(0.25, 0.22, 0.35))
                    .child(el().size(60.0, 18.0).fill(rgb(0.85, 0.7, 0.2))),
            )
            // Keep `.hit()` outside `clip_rounded` so `CLIP_HIT` does not legitimately refuse
            // sub-pixel spring glide steps whose snapped clip edges diverge from `rect_pt`.
            .child(el().key("plain-card").size(260.0, 36.0).fill(rgb(0.18, 0.28, 0.22)).hit())
            .child(el().key("spacer").size(10.0, 260.0))
            .child(el().key("off-1").size(260.0, 40.0).fill(rgb(0.4, 0.2, 0.2)))
            .child(el().key("off-2").size(260.0, 40.0).fill(rgb(0.2, 0.4, 0.2)))
            .child(el().key("off-3").size(260.0, 120.0).fill(rgb(0.2, 0.2, 0.4)));
        col().size(360.0, 380.0).child(
            col().key("vp").size(320.0, 340.0).scroll(ScrollSpec { stick_bottom: false }).child(list),
        )
    }

    for scale in [1.0f32, 1.25f32, 1.5f32, 1.75f32, 2.0f32] {
        let pow2 = super::super::shift::is_pow2_scale(scale);
        let eq_rect = |x: [f32; 4], y: [f32; 4]| {
            if pow2 { x == y } else { (0..4).all(|k| (x[k] - y[k]).abs() <= 1e-4) }
        };

        // 1. Checked mode against ordinary paint.
        let mut checked = Runtime::new((), view, (360.0, 380.0), Env::new(true, scale));
        checked.set_system_reduced_motion(false);
        checked.frame(0.0);
        checked.update(|_, tx| tx.scroll_to("vp", 0.0, 36.0));
        checked.frame(DT);
        let mut checked_hits = 0usize;
        for step in 0..30 {
            let res = checked.core_mut().loop_step_checked(DT);
            checked.frame(DT);
            if res == Err("checked against an ordinary frame") {
                assert_eq!(checked.core_mut().loop_checked(), Some((0, 0.0)), "scale={scale} step={step}");
                checked_hits += 1;
            }
        }
        assert!(checked_hits >= 10, "scale={scale}: expected rigid scroll loop_step hits, got {checked_hits}");

        // 2. Multi-tick real `loop_step` through rigid band AND across clip edge into fallback
        //    (verifies zero cumulative rounding drift at fractional DPI + PaintKeep invalidation).
        let mut fast = Runtime::new((), view, (360.0, 380.0), Env::new(true, scale));
        let mut ref_rt = Runtime::new((), view, (360.0, 380.0), Env::new(true, scale));
        enable_virtual_loop_step(&mut fast);
        ref_rt.set_system_reduced_motion(false);
        fast.frame(0.0);
        ref_rt.frame(0.0);
        fast.update(|_, tx| tx.scroll_to("vp", 0.0, 180.0));
        ref_rt.update(|_, tx| tx.scroll_to("vp", 0.0, 180.0));
        fast.frame(DT);
        ref_rt.frame(DT);
        let (mut fast_hits, mut fell_back) = (0usize, false);
        for step in 0..60 {
            match fast.core_mut().loop_step(DT) {
                Ok(_) => { fast_hits += 1; }
                Err(_) => {
                    if fast_hits > 0 { fell_back = true; }
                    fast.frame(DT);
                }
            }
            ref_rt.frame(DT);
            assert_instances_byte_eq(&fast, &ref_rt, &format!("scroll scale={scale} step={step}"));
            assert_eq!(fast.hit.overlay_hits.len(), ref_rt.hit.overlay_hits.len());
            for (&a, &b) in fast.hit.overlay_hits.iter().zip(&ref_rt.hit.overlay_hits) {
                assert!(eq_rect(a, b), "scale={scale} step={step}: overlay_hits drift {a:?} vs {b:?}");
            }
            assert_eq!(fast.hit.hits.len(), ref_rt.hit.hits.len());
            for (a, b) in fast.hit.hits.iter().zip(&ref_rt.hit.hits) {
                assert_eq!(a.0, b.0);
                assert!(eq_rect(a.1, b.1), "scale={scale} step={step}: hits drift {:?} vs {:?}", a.1, b.1);
            }
            for (&a, &b) in fast.paint.drawn.iter().zip(&ref_rt.paint.drawn) {
                assert!(eq_rect(a, b), "scale={scale} step={step}: drawn drift {a:?} vs {b:?}");
            }
        }
        assert!(fast_hits >= 3, "scale={scale}: expected rigid scroll fast frames before clip edge, got {fast_hits}");
        assert!(fell_back, "scale={scale}: expected fallback when scrolling card across clip edge");
    }
}

#[test]
fn loop_step_refuses_unsupported_tracks_raised_children_live_and_scroll_guards() {
    const DT: f64 = 1.0 / 60.0;

    // 1. LiveText mutation alongside active `Tween::linear` refuses with "a live value" and keeps wake.
    struct LiveTxtState { tw: Tween<f32>, txt: LiveText }
    fn live_txt_view(s: &LiveTxtState, _: &mut Cx<LiveTxtState>) -> El {
        col().size(240.0, 100.0)
            .child(el().size(60.0, 20.0).fill(rgb(0.3, 0.5, 0.7)).live_opacity(&s.tw))
            .child(text("init").live_text(&s.txt))
    }
    let mut rt = Runtime::new(
        LiveTxtState { tw: Tween::linear(0.2, 0.9, Duration::from_millis(400)), txt: LiveText::new("init") },
        live_txt_view, (240.0, 100.0), Env::new(true, 1.0),
    );
    enable_virtual_loop_step(&mut rt);
    rt.frame(0.0);
    rt.state.txt.set("changed");
    assert_eq!(rt.core_mut().loop_step(DT), Err("a live value"));
    assert!(rt.core().frame.live.waker().visible_pending(), "LiveText wake must not be swallowed");

    // 2. Non-opacity `prop::OFFSET` track refuses with "motion: a track".
    fn off_view(x: &f32, _: &mut Cx<f32>) -> El {
        col().size(240.0, 100.0).child(el().key("m").size(40.0, 20.0).offset(*x, 0.0).fill(rgb(0.4, 0.6, 0.8)))
    }
    let mut rt_off = Runtime::new(0.0f32, off_view, (240.0, 100.0), Env::new(true, 1.0));
    enable_virtual_loop_step(&mut rt_off);
    rt_off.frame(0.0);
    rt_off.update(|x, tx| { *x = 80.0; tx.motion(Spring::SMOOTH); });
    rt_off.frame(DT);
    assert_eq!(rt_off.core_mut().loop_step(DT), Err("motion: a track"));

    // 3. Parent whose child is `.raise()`d must NOT record as a leaf `OpacityTrackSlot`.
    fn raised_view(op: &f32, _: &mut Cx<f32>) -> El {
        col().size(200.0, 100.0).child(
            el().key("parent").size(80.0, 40.0).opacity(*op).fill(rgb(0.2, 0.4, 0.6))
                .child(el().key("lifted").size(20.0, 20.0).fill(rgb(0.9, 0.2, 0.2)).raise()),
        )
    }
    let mut rt_raise = Runtime::new(0.3f32, raised_view, (200.0, 100.0), Env::new(true, 1.0));
    enable_virtual_loop_step(&mut rt_raise);
    rt_raise.frame(0.0);
    rt_raise.update(|op, tx| { *op = 0.9; tx.motion_curve(rune_motion::Curve::tween(0.3, rune_motion::Easing::LINEAR)); });
    rt_raise.frame(DT);
    assert_eq!(rt_raise.core_mut().loop_step(DT), Err("motion: a track"), "parent with raised child must refuse");

    // 4. Opacity track watched by `on_visible` must refuse.
    fn vis_view(op: &f32, _: &mut Cx<f32>) -> El {
        col().size(200.0, 100.0).child(
            el().key("v").size(60.0, 20.0).opacity(*op).fill(rgb(0.5, 0.5, 0.5)).on_visible(|_: &mut f32, _, _| {}),
        )
    }
    let mut rt_vis = Runtime::new(0.3f32, vis_view, (200.0, 100.0), Env::new(true, 1.0));
    enable_virtual_loop_step(&mut rt_vis);
    rt_vis.frame(0.0);
    rt_vis.update(|op, tx| { *op = 0.9; tx.motion_curve(rune_motion::Curve::tween(0.3, rune_motion::Easing::LINEAR)); });
    rt_vis.frame(DT);
    assert_eq!(rt_vis.core_mut().loop_step(DT), Err("motion: a track"));

    // 5. Scroll with `on_scroll_offset`, `scroll_fade`, viewport `cutout_circle`, animating child
    //    opacity track, or hovered `.hit()` child must all refuse `ScrollSlot`.
    fn watch_scroll_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 300.0).child(
            col().key("vp").size(260.0, 260.0).scroll(ScrollSpec { stick_bottom: false }).on_scroll_offset(|_| {})
                .child(col().w_full().pt(60.0).child(el().size(100.0, 30.0).fill(rgb(0.3, 0.4, 0.5))).child(el().size(10.0, 500.0))),
        )
    }
    let mut rt_sw = Runtime::new((), watch_scroll_view, (300.0, 300.0), Env::new(true, 1.0));
    enable_virtual_loop_step(&mut rt_sw);
    rt_sw.frame(0.0);
    rt_sw.update(|_, tx| tx.scroll_to("vp", 0.0, 30.0));
    rt_sw.frame(DT);
    assert_eq!(rt_sw.core_mut().loop_step(DT), Err("motion: a scroll"));

    fn fade_scroll_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 300.0).child(
            col().key("vp").size(260.0, 260.0).scroll(ScrollSpec { stick_bottom: false }).scroll_fade(ScrollFade::strength(24.0))
                .child(col().w_full().pt(60.0).child(el().size(100.0, 30.0).fill(rgb(0.3, 0.4, 0.5))).child(el().size(10.0, 500.0))),
        )
    }
    let mut rt_sf = Runtime::new((), fade_scroll_view, (300.0, 300.0), Env::new(true, 1.0));
    enable_virtual_loop_step(&mut rt_sf);
    rt_sf.frame(0.0);
    rt_sf.update(|_, tx| tx.scroll_to("vp", 0.0, 30.0));
    rt_sf.frame(DT);
    assert_eq!(rt_sf.core_mut().loop_step(DT), Err("motion: a scroll"));

    fn cutout_scroll_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 300.0).child(
            col().key("vp").size(260.0, 260.0).scroll(ScrollSpec { stick_bottom: false }).cutout_circle([20.0, 20.0], 4.0, 8.0)
                .child(col().w_full().pt(60.0).child(el().size(100.0, 30.0).fill(rgb(0.3, 0.4, 0.5))).child(el().size(10.0, 500.0))),
        )
    }
    let mut rt_sc = Runtime::new((), cutout_scroll_view, (300.0, 300.0), Env::new(true, 1.0));
    enable_virtual_loop_step(&mut rt_sc);
    rt_sc.frame(0.0);
    rt_sc.update(|_, tx| tx.scroll_to("vp", 0.0, 30.0));
    rt_sc.frame(DT);
    assert_eq!(rt_sc.core_mut().loop_step(DT), Err("motion: a scroll"));

    fn fade_child_scroll_view(op: &f32, _: &mut Cx<f32>) -> El {
        col().size(300.0, 300.0).child(
            col().key("vp").size(260.0, 260.0).scroll(ScrollSpec { stick_bottom: false })
                .child(col().w_full().pt(60.0).child(el().key("fader").size(100.0, 30.0).opacity(*op).fill(rgb(0.3, 0.4, 0.5))).child(el().size(10.0, 500.0))),
        )
    }
    let mut rt_fc = Runtime::new(0.3f32, fade_child_scroll_view, (300.0, 300.0), Env::new(true, 1.0));
    enable_virtual_loop_step(&mut rt_fc);
    rt_fc.frame(0.0);
    rt_fc.update(|op, tx| {
        *op = 0.9;
        tx.motion_curve(rune_motion::Curve::tween(0.4, rune_motion::Easing::LINEAR));
        tx.scroll_to("vp", 0.0, 30.0);
    });
    rt_fc.frame(DT);
    assert_eq!(rt_fc.core_mut().loop_step(DT), Err("motion: a scroll"), "scroll containing fading child track must refuse");

    fn hit_scroll_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 300.0).child(
            col().key("vp").size(260.0, 260.0).scroll(ScrollSpec { stick_bottom: false })
                .child(col().w_full().pt(60.0).child(el().size(100.0, 30.0).fill(rgb(0.3, 0.4, 0.5)).hit()).child(el().size(10.0, 500.0))),
        )
    }
    let mut rt_hit = Runtime::new((), hit_scroll_view, (300.0, 300.0), Env::new(true, 1.0));
    enable_virtual_loop_step(&mut rt_hit);
    rt_hit.frame(0.0);
    rt_hit.pointer_move(80.0, 75.0);
    rt_hit.update(|_, tx| tx.scroll_to("vp", 0.0, 30.0));
    rt_hit.frame(DT);
    assert_eq!(rt_hit.core_mut().loop_step(DT), Err("motion: a scroll"), "hovered El::hit() child inside scroll must refuse");
}

#[test]
fn loop_step_rigid_scroll_works_alongside_sibling_sticky_and_unrelated_above_overlays() { let _sp = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    const DT: f64 = 1.0 / 120.0;
    fn build_view(lifted: bool) -> El {
        let sidebar = col().key("sidebar").size(220.0, 340.0).scroll(ScrollSpec { stick_bottom: false }).child(
            col().w_full()
                .child(el().key("hdr").size(200.0, 28.0).fill(rgb(0.5, 0.2, 0.3)).sticky_top(0.0))
                .child(el().key("sidebar-btn").size(120.0, 28.0).fill(rgb(0.2, 0.5, 0.6)))
                .child(el().size(200.0, 600.0).fill(rgb(0.15, 0.15, 0.2))),
        );
        let main = col().key("main").size(320.0, 340.0).scroll(ScrollSpec { stick_bottom: false }).child(
            col().w_full().pt(80.0).gap(12.0)
                .child(el().key("card-1").size(260.0, 36.0).fill(rgb(0.2, 0.3, 0.45)))
                .child(
                    el().key("card-2").size(260.0, 36.0).clip_rounded(8.0).fill(rgb(0.25, 0.22, 0.35))
                        .child(el().size(60.0, 18.0).fill(rgb(0.85, 0.7, 0.2))),
                )
                .child(el().key("spacer").size(10.0, 260.0))
                .child(el().key("off-1").size(260.0, 40.0).fill(rgb(0.4, 0.2, 0.2)))
                .child(el().key("off-2").size(260.0, 120.0).fill(rgb(0.2, 0.2, 0.4))),
        );
        let pop = el().key("pop").size(80.0, 24.0).fill(rgb(0.9, 0.7, 0.2)).above("sidebar-btn", 6.0);
        if lifted {
            // Wrap `pop` in an earlier `place = 0` sibling so `pop` stays before `sidebar-btn`
            // in base rank even while `has_sticky` is true, forcing `lifted_anchors` non-empty.
            row().size(640.0, 380.0).child(el().child(pop)).child(sidebar).child(main)
        } else {
            row().size(640.0, 380.0).child(sidebar).child(main).child(pop)
        }
    }
    fn view(lifted: &bool, _: &mut Cx<bool>) -> El {
        build_view(*lifted)
    }

    for lifted in [false, true] {
        for scale in [1.0f32, 1.5f32] {
            let pow2 = super::super::shift::is_pow2_scale(scale);
            let eq_f32 = |a: f32, b: f32| if pow2 { a == b } else { (a - b).abs() <= 1e-4 };

            // 1. Checked mode: scrolling unrelated "main" takes loop_step bit-exact even with
            //    sibling sticky header + external anchored overlay (lifted or non-lifted).
            let mut checked = Runtime::new(lifted, view, (640.0, 380.0), Env::new(true, scale));
            checked.set_system_reduced_motion(false);
            checked.frame(0.0);
            assert!(checked.core().tree.has_sticky, "tree must have sticky header");
            assert!(checked.core().tree.has_above, "tree must have anchored overlay");
            assert_eq!(checked.core().paint.has_lifted_anchors(), lifted, "lifted={lifted}: expected lifted anchor state");
            checked.update(|_, tx| tx.scroll_to("main", 0.0, 36.0));
            checked.frame(DT);
            let mut checked_hits = 0usize;
            for step in 0..30 {
                let res = checked.core_mut().loop_step_checked(DT);
                checked.frame(DT);
                if res == Err("checked against an ordinary frame") {
                    assert_eq!(checked.core_mut().loop_checked(), Some((0, 0.0)), "lifted={lifted} scale={scale} step={step}");
                    checked_hits += 1;
                }
            }
            assert!(checked_hits >= 10, "lifted={lifted} scale={scale}: expected rigid scroll loop_step hits, got {checked_hits}");

            // 2. Multi-tick real loop_step through rigid band and across clip edge into fallback,
            //    verifying byte-exact instances, drawn rects, and sticky_frame parity.
            let mut fast = Runtime::new(lifted, view, (640.0, 380.0), Env::new(true, scale));
            let mut ref_rt = Runtime::new(lifted, view, (640.0, 380.0), Env::new(true, scale));
            enable_virtual_loop_step(&mut fast);
            ref_rt.set_system_reduced_motion(false);
            fast.frame(0.0);
            ref_rt.frame(0.0);
            fast.update(|_, tx| tx.scroll_to("main", 0.0, 180.0));
            ref_rt.update(|_, tx| tx.scroll_to("main", 0.0, 180.0));
            fast.frame(DT);
            ref_rt.frame(DT);
            let (mut fast_hits, mut fell_back) = (0usize, false);
            for step in 0..60 {
                match fast.core_mut().loop_step(DT) {
                    Ok(_) => { fast_hits += 1; }
                    Err(_) => {
                        if fast_hits > 0 { fell_back = true; }
                        fast.frame(DT);
                    }
                }
                ref_rt.frame(DT);
                assert_instances_byte_eq(&fast, &ref_rt, &format!("lifted={lifted} scale={scale} step={step}"));
                for (&a, &b) in fast.paint.drawn.iter().zip(&ref_rt.paint.drawn) {
                    assert!((0..4).all(|k| eq_f32(a[k], b[k])), "lifted={lifted} scale={scale} step={step}: drawn {a:?} vs {b:?}");
                }
                assert_eq!(fast.scroll.sticky_frame.len(), ref_rt.scroll.sticky_frame.len());
                for (&a, &b) in fast.scroll.sticky_frame.iter().zip(&ref_rt.scroll.sticky_frame) {
                    assert!((0..8).all(|k| a[k] == b[k] || eq_f32(a[k], b[k])), "lifted={lifted} scale={scale} step={step}: sticky_frame {a:?} vs {b:?}");
                }
            }
            assert!(fast_hits >= 3, "lifted={lifted} scale={scale}: expected real loop_step hits, got {fast_hits}");
            assert!(fell_back, "lifted={lifted} scale={scale}: expected clip-edge fallback");
        }

        // 3. Scrolling "sidebar" (which owns the sticky header) must still disqualify cleanly
        //    and keep the sticky header pinned at y == 0.0.
        let mut sticky_rt = Runtime::new(lifted, view, (640.0, 380.0), Env::new(true, 1.0));
        let mut ref_sticky = Runtime::new(lifted, view, (640.0, 380.0), Env::new(true, 1.0));
        enable_virtual_loop_step(&mut sticky_rt);
        ref_sticky.set_system_reduced_motion(false);
        sticky_rt.frame(0.0);
        ref_sticky.frame(0.0);
        sticky_rt.update(|_, tx| tx.scroll_to("sidebar", 0.0, 120.0));
        ref_sticky.update(|_, tx| tx.scroll_to("sidebar", 0.0, 120.0));
        sticky_rt.frame(DT);
        ref_sticky.frame(DT);
        assert_eq!(sticky_rt.core_mut().loop_step(DT), Err("motion: a scroll"), "lifted={lifted}: sticky viewport must refuse loop_step");
        for step in 0..60 {
            let scrolling = (sticky_rt.motion.anim_sources() & AnimSource::SCROLL) != 0;
            let res = sticky_rt.core_mut().loop_step(DT);
            if scrolling {
                assert_eq!(res, Err("motion: a scroll"), "lifted={lifted} step={step}");
            } else {
                assert!(res.is_err(), "lifted={lifted} step={step}: sticky sidebar must never take loop_step");
            }
            sticky_rt.frame(DT);
            ref_sticky.frame(DT);
            assert_instances_byte_eq(&sticky_rt, &ref_sticky, &format!("sticky sidebar lifted={lifted} step={step}"));
        }
        let hdr_idx = sticky_rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("hdr")).unwrap();
        assert!(sticky_rt.paint.drawn[hdr_idx][1].abs() < 0.5, "lifted={lifted}: sticky header must stay pinned at top, got y={}", sticky_rt.paint.drawn[hdr_idx][1]);
    }
}

#[test]
fn loop_step_scroll_disqualifies_viewport_owning_external_above_anchor_or_boundary() {
    const DT: f64 = 1.0 / 120.0;

    // 1. External El::above anchored to a node inside "vp" (both after and lifted before "vp")
    //    must disqualify "vp" and keep the overlay moving with its anchor.
    fn anchored_inside_view(lifted: &bool, _: &mut Cx<bool>) -> El {
        let vp = col().key("vp").size(320.0, 340.0).scroll(ScrollSpec { stick_bottom: false }).child(
            col().w_full().pt(80.0).gap(12.0)
                .child(el().key("anchor-row").size(260.0, 36.0).fill(rgb(0.2, 0.3, 0.45)))
                .child(el().key("spacer").size(10.0, 260.0))
                .child(el().key("off").size(260.0, 160.0).fill(rgb(0.2, 0.2, 0.4))),
        );
        let pop = el().key("pop").size(80.0, 24.0).fill(rgb(0.9, 0.7, 0.2)).above("anchor-row", 6.0);
        if *lifted {
            col().size(360.0, 380.0).child(pop).child(vp)
        } else {
            col().size(360.0, 380.0).child(vp).child(pop)
        }
    }
    for lifted in [false, true] {
        let mut rt = Runtime::new(lifted, anchored_inside_view, (360.0, 380.0), Env::new(true, 1.0));
        let mut ref_rt = Runtime::new(lifted, anchored_inside_view, (360.0, 380.0), Env::new(true, 1.0));
        enable_virtual_loop_step(&mut rt);
        ref_rt.set_system_reduced_motion(false);
        rt.frame(0.0);
        ref_rt.frame(0.0);
        let pop_idx = rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("pop")).unwrap();
        let pop_y_before = rt.paint.drawn[pop_idx][1];
        rt.update(|_, tx| tx.scroll_to("vp", 0.0, 40.0));
        ref_rt.update(|_, tx| tx.scroll_to("vp", 0.0, 40.0));
        rt.frame(DT);
        ref_rt.frame(DT);
        assert_eq!(rt.core().paint.has_lifted_anchors(), lifted, "lifted={lifted}: expected lifted anchor state");
        assert_eq!(rt.core_mut().loop_step(DT), Err("motion: a scroll"), "lifted={lifted}: anchored target inside vp must refuse");
        for step in 0..60 {
            let scrolling = (rt.motion.anim_sources() & AnimSource::SCROLL) != 0;
            let res = rt.core_mut().loop_step(DT);
            if scrolling {
                assert_eq!(res, Err("motion: a scroll"), "lifted={lifted} step={step}: anchored target inside vp must refuse");
            } else {
                assert!(res.is_err(), "lifted={lifted} step={step}: must never take loop_step");
            }
            rt.frame(DT);
            ref_rt.frame(DT);
            assert_instances_byte_eq(&rt, &ref_rt, &format!("anchored inside lifted={lifted} step={step}"));
        }
        let pop_y_after = rt.paint.drawn[pop_idx][1];
        assert!(pop_y_after < pop_y_before - 20.0, "lifted={lifted}: overlay must scroll with anchor ({pop_y_before} -> {pop_y_after})");
    }

    // 2. External El::anchored with anchor outside "vp" but El::anchored_in boundary inside "vp"
    //    must also disqualify "vp".
    fn boundary_inside_view(backdrop: &bool, _: &mut Cx<bool>) -> El {
        let vp = col().key("vp").size(320.0, 340.0).scroll(ScrollSpec { stick_bottom: false }).child(
            col().w_full().pt(80.0).gap(12.0)
                .child(el().key("inner-bound").size(260.0, 120.0).fill(rgb(0.2, 0.3, 0.45)))
                .child(el().key("spacer").size(10.0, 260.0))
                .child(el().key("off").size(260.0, 160.0).fill(rgb(0.2, 0.2, 0.4))),
        );
        let pop = if *backdrop {
            el().key("pop").size(80.0, 24.0).fill(rgb(0.9, 0.7, 0.2))
                .anchored_backdrop("outside-btn")
                .anchored_in("inner-bound")
        } else {
            el().key("pop").size(80.0, 24.0).fill(rgb(0.9, 0.7, 0.2))
                .anchored("outside-btn", Side::Right, Align::Start, 6.0)
                .anchored_in("inner-bound")
        };
        row().size(500.0, 380.0)
            .child(el().key("outside-btn").size(80.0, 28.0).fill(rgb(0.3, 0.5, 0.7)))
            .child(vp)
            .child(pop)
    }
    for backdrop in [false, true] {
        let mut rt = Runtime::new(backdrop, boundary_inside_view, (500.0, 380.0), Env::new(true, 1.0));
        enable_virtual_loop_step(&mut rt);
        rt.frame(0.0);
        rt.update(|_, tx| tx.scroll_to("vp", 0.0, 40.0));
        rt.frame(DT);
        assert_eq!(rt.core_mut().loop_step(DT), Err("motion: a scroll"), "backdrop={backdrop}: anchored_in boundary inside vp must refuse");
    }

    // 3. A scroll viewport that itself carries sticky or above must refuse loop_step.
    fn self_sticky_vp(_: &(), _: &mut Cx<()>) -> El {
        col().size(360.0, 380.0).child(
            col().key("vp").size(320.0, 340.0).scroll(ScrollSpec { stick_bottom: false }).sticky_top(0.0).child(
                col().w_full().pt(80.0)
                    .child(el().size(260.0, 36.0).fill(rgb(0.2, 0.3, 0.45)))
                    .child(el().size(10.0, 420.0)),
            ),
        )
    }
    let mut rt_ss = Runtime::new((), self_sticky_vp, (360.0, 380.0), Env::new(true, 1.0));
    enable_virtual_loop_step(&mut rt_ss);
    rt_ss.frame(0.0);
    rt_ss.update(|_, tx| tx.scroll_to("vp", 0.0, 40.0));
    rt_ss.frame(DT);
    assert_eq!(rt_ss.core_mut().loop_step(DT), Err("motion: a scroll"), "sticky viewport itself must refuse");

    fn self_above_vp(_: &(), _: &mut Cx<()>) -> El {
        col().size(480.0, 480.0)
            .child(el().key("trig").size(80.0, 28.0).fill(rgb(0.3, 0.5, 0.7)))
            .child(
                col().key("vp").size(320.0, 340.0).scroll(ScrollSpec { stick_bottom: false })
                    .anchored("trig", Side::Bottom, Align::Start, 6.0)
                    .child(
                        col().w_full().pt(80.0)
                            .child(el().size(260.0, 36.0).fill(rgb(0.2, 0.3, 0.45)))
                            .child(el().size(10.0, 420.0)),
                    ),
            )
    }
    let mut rt_sa = Runtime::new((), self_above_vp, (480.0, 480.0), Env::new(true, 1.0));
    enable_virtual_loop_step(&mut rt_sa);
    rt_sa.frame(0.0);
    rt_sa.update(|_, tx| tx.scroll_to("vp", 0.0, 40.0));
    rt_sa.frame(DT);
    assert_eq!(rt_sa.core_mut().loop_step(DT), Err("motion: a scroll"), "above viewport itself must refuse");
}

#[test]
fn scroll_slot_pool_reuses_capacities_across_builds_and_releases_on_rest() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    const DT: f64 = 1.0 / 60.0;

    fn view(tick: &u32, _: &mut Cx<u32>) -> El {
        let sidebar = col().key("sidebar").size(100.0, 340.0).scroll(ScrollSpec { stick_bottom: false }).child(
            col().w_full()
                .child(el().key("hdr-sticky").size(80.0, 24.0).fill(rgb(0.4, 0.2, 0.3)).sticky_top(0.0))
                .child(el().size(80.0, 500.0).fill(rgb(0.15, 0.15, 0.2))),
        );
        // Viewport A exercises hits + INNER_CLIP + INNER_ROUND + INNER_HOVER (group_rects).
        let vp_a = col().key("vp-a").size(240.0, 340.0).scroll(ScrollSpec { stick_bottom: false }).child(
            col().w_full().pt(80.0).gap(10.0)
                .child(
                    el().key("card-1")
                        .size(200.0, 30.0)
                        .fill(rgb(0.2, 0.3, 0.45))
                        .on_press(|_: &mut u32| {}),
                )
                .child(
                    el().key("card-2")
                        .size(200.0, 30.0)
                        .clip_rounded(8.0)
                        .hover_fill(rgb(0.35, 0.3, 0.5))
                        .fill(rgb(0.25, 0.22, 0.35))
                        .child(el().size(60.0, 14.0).fill(rgb(0.85, 0.7, 0.2))),
                )
                .child(el().key("card-3").size(200.0, 30.0).fill(rgb(0.2, 0.35, 0.3)))
                .child(el().key("spacer-a").size(10.0, 260.0))
                .child(el().key("off-a1").size(200.0, 40.0).fill(rgb(0.4, 0.2, 0.2)))
                .child(el().key("off-a2").size(200.0, 120.0).fill(rgb(0.2, 0.2, 0.4))),
        );
        // Viewport B is a distinct viewport with different flags (plain rects only: no clip/hover/hits).
        let vp_b = col().key("vp-b").size(180.0, 340.0).scroll(ScrollSpec { stick_bottom: false }).child(
            col().w_full().pt(80.0).gap(10.0)
                .child(el().key("plain-1").size(140.0, 30.0).fill(rgb(0.2, 0.4, 0.3)))
                .child(el().key("spacer-b").size(10.0, 280.0))
                .child(el().key("off-b1").size(140.0, 160.0).fill(rgb(0.3, 0.2, 0.4))),
        );
        row()
            .size(620.0, 360.0)
            .child(
                el().key("tick-box")
                    .size(40.0 + (*tick as f32), 20.0)
                    .fill(rgb(0.3, 0.3, 0.3)),
            )
            .child(sidebar)
            .child(vp_a)
            .child(vp_b)
    }

    // Non-power-of-two scale (1.5x) exercises PaintedScrollBase + base_clip_ids + base_cold_ids.
    let mut rt = Runtime::new(0u32, view, (620.0, 360.0), Env::new(true, 1.5));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to("vp-a", 0.0, 40.0));
    rt.frame(DT);

    let (paints1, scrolls_ptr1, scrolls_cap1, caps1) = {
        let cyc = &rt.core().paint.keep.or_init().cycles;
        assert_eq!(cyc.scrolls.len(), 1, "active non-pow2 scroll must record a ScrollSlot");
        assert!(cyc.scroll_pool.is_empty());
        assert!(cyc.retained_bytes() > 0);
        let c = cyc.scrolls[0].pool_caps();
        assert!(c.0 > 0, "PaintedScrollBase::drawn capacity must be > 0");
        assert!(c.1 > 0, "PaintedScrollBase::inh capacity must be > 0");
        assert!(c.2 > 0, "PaintedScrollBase::hits capacity must be > 0");
        assert!(c.3 > 0, "PaintedScrollBase::group_rects capacity must be > 0");
        assert!(c.4 > 0, "base_clip_ids capacity must be > 0");
        assert!(c.5 > 0, "base_cold_ids capacity must be > 0");
        assert_ne!(c.6, 0, "PaintedScrollBase::drawn pointer must be non-null");
        (rt.core().paint_count(), cyc.scrolls.as_ptr().addr(), cyc.scrolls.capacity(), c)
    };

    // Two consecutive forced full build() frames on vp-a reuse outer + inner Vec capacities in place.
    let mut bytes_after_build2 = 0usize;
    for pass in 1..=2u32 {
        rt.update(|t, tx| {
            *t += 1;
            tx.instant();
        });
        rt.frame(DT);
        let cyc = &rt.core().paint.keep.or_init().cycles;
        assert_eq!(rt.core().paint_count(), paints1 + u64::from(pass));
        assert_eq!(cyc.scrolls.len(), 1, "pass {pass}: active scroll must keep 1 ScrollSlot");
        assert!(cyc.scroll_pool.is_empty(), "pass {pass}: recycled slot must be popped back into scrolls");
        assert_eq!(cyc.scrolls.as_ptr().addr(), scrolls_ptr1, "pass {pass}: outer scrolls Vec must reuse allocation");
        assert!(cyc.scrolls.capacity() >= scrolls_cap1 && cyc.scrolls.capacity() == scrolls_cap1);
        assert_eq!(
            cyc.scrolls[0].pool_caps(),
            caps1,
            "pass {pass}: inner ScrollSlot & PaintedScrollBase Vec capacities/pointers must reuse in place"
        );
        if pass == 1 {
            bytes_after_build2 = cyc.retained_bytes();
        } else {
            assert_eq!(cyc.retained_bytes(), bytes_after_build2, "sticky_frame capacity must stabilize after first reuse");
        }
    }

    // Settle vp-a so its cleared slot parks in scroll_pool, then scroll vp-b (different viewport & flags).
    for _ in 0..180 {
        if !rt.frame(DT) {
            break;
        }
    }
    rt.update(|t, tx| {
        *t += 1;
        tx.instant();
    });
    rt.frame(DT);
    assert!(rt.core().paint.keep.or_init().cycles.scrolls.is_empty());
    assert_eq!(rt.core().paint.keep.or_init().cycles.scroll_pool.len(), 1);

    rt.update(|_, tx| tx.scroll_to("vp-b", 0.0, 40.0));
    rt.frame(DT);
    {
        let cyc = &rt.core().paint.keep.or_init().cycles;
        assert_eq!(cyc.scrolls.len(), 1, "scrolling vp-b must record a ScrollSlot");
        assert!(cyc.scroll_pool.is_empty(), "vp-b must recycle vp-a's parked ScrollSlot");
        let cb = cyc.scrolls[0].pool_caps();
        assert!(cb.0 >= caps1.0, "drawn capacity must carry over across viewports ({} >= {})", cb.0, caps1.0);
        assert!(cb.1 >= caps1.1, "inh capacity must carry over across viewports");
        assert!(cb.2 >= caps1.2, "hits capacity must be preserved even when vp-b has 0 hits");
        assert!(cb.3 >= caps1.3, "group_rects capacity must be preserved even when vp-b has no hover");
        assert!(cb.4 >= caps1.4, "base_clip_ids capacity must be preserved even when vp-b has no inner clips");
        assert!(cb.5 >= caps1.5, "base_cold_ids capacity must be preserved even when vp-b has no cold flags");
        assert_eq!(cb.6, caps1.6, "vp-b must reuse vp-a's PaintedScrollBase::drawn heap allocation");
    }

    // Settle vp-b, park slot in scroll_pool, verify retained_bytes, then release on rest().
    for _ in 0..180 {
        if !rt.frame(DT) {
            break;
        }
    }
    rt.update(|t, _| *t += 1);
    rt.frame(DT);
    let pooled_bytes = {
        let cyc = &rt.core().paint.keep.or_init().cycles;
        assert!(cyc.scrolls.is_empty(), "settled scroll must record 0 active ScrollSlots");
        assert_eq!(cyc.scroll_pool.len(), 1, "cleared ScrollSlot must stay parked in scroll_pool until rest");
        let b = cyc.retained_bytes();
        assert!(b > std::mem::size_of::<scroll::ScrollSlot>(), "retained_bytes must include pooled inner Vecs");
        b
    };

    rt.core_mut().rest();
    let cyc = &rt.core().paint.keep.or_init().cycles;
    assert!(cyc.scroll_pool.is_empty(), "rest() must clear scroll_pool");
    assert_eq!(cyc.scroll_pool.capacity(), 0, "rest() must release scroll_pool backing allocation");
    assert!(
        cyc.retained_bytes() < pooled_bytes,
        "retained_bytes must drop after rest() releases pooled ScrollSlot buffers"
    );
    assert_eq!(
        cyc.retained_bytes(),
        cyc.scrolls.capacity() * std::mem::size_of::<scroll::ScrollSlot>()
    );
}

fn mark_caches_resident<S: 'static>(rt: &mut Runtime<S>) {
    let ids: Vec<_> = rt.paint.node_caches.or_init().iter().map(|(&id, e)| (id.0, e.signature)).collect();
    for (id, sig) in ids { rt.text.atlas.resident_caches.insert(id, sig); }
}

fn arm_manual<S: 'static>(rt: &mut Runtime<S>) {
    enable_virtual_loop_step(rt);
    rt.core_mut().frame.set_test_clock(crate::ManualClock::new(60.0));
}

fn run_checked_steps<S: 'static>(rt: &mut Runtime<S>, n: usize, dt: f64, label: &str) -> (usize, Option<&'static str>) {
    let mut hits = 0usize;
    for step in 0..n {
        let res = rt.core_mut().loop_step_checked(dt);
        rt.frame(dt);
        match res {
            Err("checked against an ordinary frame") => { assert_eq!(rt.core_mut().loop_checked(), Some((0, 0.0)), "{label} step={step}"); hits += 1; }
            Err(why) => return (hits, Some(why)),
            Ok(_) => unreachable!("loop_step_checked never commits"),
        }
    }
    (hits, None)
}

#[test]
fn loop_step_patches_cached_live_offset_strips_and_preserves_wakes() {
    const DT: f64 = 1.0 / 60.0;
    struct StripState { tween: Tween<[f32; 2]>, label: LiveText }
    fn strip(s: &StripState) -> El {
        let cached = el().w(264.4).h(44.0).cache_key(1)
            .child(el().absolute(4.0, 4.0).size(80.0, 32.0).fill(rgb(0.2, 0.6, 0.9)))
            .child(el().absolute(100.0, 8.0).size(90.0, 24.0).fill(rgb(0.9, 0.5, 0.2)))
            .child(el().absolute(263.0, 4.0).size(1.0, 10.0).fill(rgb(0.5, 0.5, 0.5)));
        let mover = el().absolute(0.0, 0.0).w(264.4).h(44.0).live_offset(&s.tween).child(cached);
        col().child(text("seq 1").h(16.0).live_text(&s.label)).child(el().w(260.0).h(44.0).clip_x().child(mover))
    }
    fn view(s: &StripState, _: &mut Cx<StripState>) -> El {
        col().size(320.0, 260.0).padding(12.0).gap(8.0).child(strip(s)).child(strip(s)).child(strip(s))
    }
    let mk = || StripState { tween: Tween::linear([0.0f32, 0.0], [-27.0, 0.0], Duration::from_millis(400)), label: LiveText::new("seq 1") };
    for scale in [1.0f32, 1.5f32, 2.0f32] {
        let mut rt = Runtime::new(mk(), view, (320.0, 260.0), Env::new(true, scale));
        rt.set_system_reduced_motion(false); rt.frame(0.0); mark_caches_resident(&mut rt); rt.frame(DT);
        assert_eq!(rt.paint.keep.or_init().cycles.offsets.len(), 3, "scale={scale}");
        let (hits, why) = run_checked_steps(&mut rt, 35, DT, &format!("scale={scale}"));
        assert!(hits >= 15 && why == Some("a live value") && rt.clock >= 0.4 - 1e-6, "scale={scale}: hits={hits} why={why:?} t={}", rt.clock);
    }
    let (mut fast, mut ref_rt) = (Runtime::new(mk(), view, (320.0, 260.0), Env::new(true, 2.0)), Runtime::new(mk(), view, (320.0, 260.0), Env::new(true, 2.0)));
    arm_manual(&mut fast); ref_rt.set_system_reduced_motion(false);
    fast.frame(0.0); mark_caches_resident(&mut fast); fast.core_mut().frame.test_clock_mut().unwrap().step(); fast.frame(DT);
    ref_rt.frame(0.0); mark_caches_resident(&mut ref_rt); ref_rt.core_mut().set_loop_check_clock(fast.clock); ref_rt.frame(DT);
    let n = fast.tree.nodes.len();
    let seen0: Vec<bool> = (0..n).map(|i| fast.paint.seen[i]).collect();
    let (mut fast_hits, mut max_patched, mut saw_seen_flip, mut fell_back) = (0, 0, false, false);
    for step in 0..30 {
        fast.core_mut().frame.test_clock_mut().unwrap().step();
        let kb0 = fast.paint.keep.or_init().keep_begin_count;
        match fast.core_mut().loop_step(DT) {
            Ok(p) => { assert_eq!(fast.paint.keep.or_init().keep_begin_count, kb0); saw_seen_flip |= (0..n).any(|i| fast.paint.seen[i] != seen0[i]); fast_hits += 1; max_patched = max_patched.max(p.len()); }
            Err(_) => { if fast_hits > 0 { fell_back = true; } fast.frame(DT); }
        }
        ref_rt.core_mut().set_loop_check_clock(fast.clock); ref_rt.frame(DT);
        assert_instances_byte_eq(&fast, &ref_rt, &format!("cached offset step={step}"));
        assert_eq!(fast.paint.drawn, ref_rt.paint.drawn, "drawn mismatch step={step}");
        assert!((0..n).all(|i| fast.paint.seen[i] == ref_rt.paint.seen[i]), "seen mismatch step={step}");
    }
    assert!(fast_hits >= 15 && max_patched == 3 && saw_seen_flip && fell_back);
    let mut wake_rt = Runtime::new(mk(), view, (320.0, 260.0), Env::new(true, 1.0));
    arm_manual(&mut wake_rt); wake_rt.frame(0.0); mark_caches_resident(&mut wake_rt);
    wake_rt.core_mut().frame.test_clock_mut().unwrap().step(); wake_rt.frame(DT);
    wake_rt.state.label.set("seq 2"); wake_rt.core_mut().frame.test_clock_mut().unwrap().step();
    assert_eq!(wake_rt.core_mut().loop_step(DT), Err("a live value"));
    assert!(wake_rt.core().frame.live.waker().visible_pending() && wake_rt.core().live_pending());
}

#[test]
fn loop_step_offset_visibility_crossing_rigid_hits_and_fail_closed_guards() {
    const DT: f64 = 1.0 / 60.0;
    fn exit_view(tw: &Tween<[f32; 2]>, _: &mut Cx<Tween<[f32; 2]>>) -> El {
        el().w(200.0).h(60.0).clip_x().child(el().absolute(10.0, 4.0).w(40.0).h(40.0).live_offset(tw).child(el().w(40.0).h(40.0).cache_key(1).child(el().size(40.0, 40.0).fill(rgb(0.3, 0.7, 0.5)))))
    }
    let mut exit_rt = Runtime::new(Tween::linear([0.0, 0.0], [-120.0, 0.0], Duration::from_millis(400)), exit_view, (200.0, 60.0), Env::new(true, 1.0));
    exit_rt.set_system_reduced_motion(false); exit_rt.frame(0.0); mark_caches_resident(&mut exit_rt); exit_rt.frame(DT);
    assert_eq!(exit_rt.paint.keep.or_init().cycles.offsets.len(), 1);
    let (hits, why) = run_checked_steps(&mut exit_rt, 16, DT, "exit");
    assert!((5..=10).contains(&hits) && why == Some("a live value") && exit_rt.clock < 0.3, "hits={hits} why={why:?} t={}", exit_rt.clock);

    fn rigid_view(tw: &Tween<[f32; 2]>, _: &mut Cx<Tween<[f32; 2]>>) -> El {
        el().size(200.0, 100.0).clip_soft(0.0).child(el().absolute(20.0, 20.0).size(40.0, 24.0).fill(rgb(0.4, 0.5, 0.8)).hit().live_offset(tw))
    }
    let mut rigid = Runtime::new(Tween::linear([0.0, 0.0], [160.0, 0.0], Duration::from_millis(400)), rigid_view, (200.0, 100.0), Env::new(true, 1.0));
    rigid.set_system_reduced_motion(false); rigid.frame(0.0);
    assert_eq!(rigid.paint.keep.or_init().cycles.offsets.len(), 1, "rigid live_offset root must qualify");
    let (rhits, rwhy) = run_checked_steps(&mut rigid, 24, DT, "rigid");
    assert!((10..=21).contains(&rhits) && rwhy == Some("a live value") && rigid.clock < 0.39, "rhits={rhits} rwhy={rwhy:?} t={}", rigid.clock);

    let mk_hit = || Runtime::new(Tween::linear([0.0, 0.0], [6.0, 0.0], Duration::from_secs(1)), rigid_view, (200.0, 100.0), Env::new(true, 1.0));
    let (mut hit_rt, mut hit_ref) = (mk_hit(), mk_hit());
    arm_manual(&mut hit_rt); hit_ref.set_system_reduced_motion(false);
    hit_rt.frame(0.0); hit_ref.frame(0.0);
    assert_eq!(hit_rt.core_mut().loop_step(0.0), Ok(Vec::new()));
    hit_rt.core_mut().frame.test_clock_mut().unwrap().step();
    assert_eq!(hit_rt.core_mut().loop_step(DT), Ok(Vec::new()));
    hit_ref.core_mut().set_loop_check_clock(hit_rt.clock); hit_ref.frame(DT);
    assert_eq!(hit_rt.hit.hits, hit_ref.hit.hits);
    assert_eq!(hit_rt.hit.wheel_hits, hit_ref.hit.wheel_hits);
    assert_eq!(hit_rt.hit.overlay_hits, vec![[20.09375, 20.0, 60.09375, 44.0]]);
    assert_eq!((&hit_rt.hit.overlay_hits, &hit_rt.paint.drawn), (&hit_ref.hit.overlay_hits, &hit_ref.paint.drawn));

    fn bad_text(tw: &Tween<[f32; 2]>, _: &mut Cx<Tween<[f32; 2]>>) -> El {
        el().size(200.0, 80.0).clip_soft(0.0).child(text("hi").absolute(20.0, 20.0).live_offset(tw))
    }
    let mut bt = Runtime::new(Tween::linear([0.0, 0.0], [20.0, 0.0], Duration::from_millis(400)), bad_text, (200.0, 80.0), Env::new(true, 1.5));
    arm_manual(&mut bt); bt.frame(0.0);
    assert!(bt.paint.keep.or_init().cycles.offsets.is_empty() && bt.core_mut().loop_step(DT) == Err("a live value"));

    fn bad_cached(s: &(Tween<[f32; 2]>, bool), _: &mut Cx<(Tween<[f32; 2]>, bool)>) -> El {
        let leaf = if s.1 { el().size(20.0, 20.0).rotate(0.4).fill(Color::WHITE) } else { el().size(20.0, 20.0).scale(1.5).fill(Color::WHITE) };
        el().w(200.0).h(60.0).clip_x().child(el().absolute(10.0, 4.0).w(60.0).h(40.0).live_offset(&s.0).child(el().w(60.0).h(40.0).cache_key(1).child(leaf)))
    }
    for rotated in [true, false] {
        let mut bc = Runtime::new((Tween::linear([0.0, 0.0], [-20.0, 0.0], Duration::from_millis(400)), rotated), bad_cached, (200.0, 60.0), Env::new(true, 1.0));
        arm_manual(&mut bc); bc.frame(0.0); mark_caches_resident(&mut bc); bc.core_mut().frame.test_clock_mut().unwrap().step(); bc.frame(DT);
        assert!(bc.paint.keep.or_init().cycles.offsets.is_empty() && bc.core_mut().loop_step(DT) == Err("a live value"), "rotated={rotated}");
    }
}
