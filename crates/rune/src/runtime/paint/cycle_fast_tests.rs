use super::*;
use crate::el::{El, col, el, icon, row, text};
use crate::{Color, Cx, Env, Live, LiveText, Runtime, ScrollFade, ScrollSpec, Spring, TextStyle};
use crate::render::KIND_LAYER;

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
    assert!(checked.instances.iter().any(|q| q.params[1] == KIND_LAYER), "mid-fade multi-child panel must isolate");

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

    // Run real `loop_step` side by side with an ordinary-frame reference and assert byte equality
    // on every intermediate step AND on the settling ordinary frame after.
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
    assert!(!fast.instances.iter().any(|q| q.params[1] == KIND_LAYER), "settled frame must drop KIND_LAYER");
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
    let mut hits = 0usize;
    for step in 0..14 {
        assert_eq!(rt.core_mut().loop_step_checked(DT), Err("checked against an ordinary frame"), "step {step}");
        rt.frame(DT);
        assert_eq!(rt.core_mut().loop_checked(), Some((0, 0.0)), "step {step}: combined track+rotation exact");
        hits += 1;
    }
    assert_eq!(hits, 14);
}

#[test]
fn loop_step_patches_direct_live_opacity_and_live_spring_bit_exact() {
    struct State {
        leaf: Live<f32>,
        panel: Live<f32>,
        sprung: Live<f32>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(320.0, 200.0).gap(8.0)
            .child(el().key("leaf").size(100.0, 24.0).fill(rgb(0.25, 0.6, 0.9)).live_opacity(&s.leaf))
            .child(
                row().key("panel").size(140.0, 32.0).gap(6.0).fill(rgb(0.2, 0.25, 0.3)).live_opacity(&s.panel)
                    .child(el().size(20.0, 20.0).fill(rgb(0.9, 0.5, 0.2)))
                    .child(el().size(20.0, 20.0).fill(rgb(0.4, 0.9, 0.5))),
            )
            .child(el().key("sprung").size(100.0, 24.0).fill(rgb(0.7, 0.3, 0.6)).live_opacity(s.sprung.smooth(Spring::SMOOTH)))
    }

    let mk = || State { leaf: Live::new(0.8), panel: Live::new(1.0), sprung: Live::new(0.8) };
    let mut fast = Runtime::new(mk(), view, (320.0, 200.0), Env::new(true, 1.0));
    let mut ref_rt = Runtime::new(mk(), view, (320.0, 200.0), Env::new(true, 1.0));
    enable_virtual_loop_step(&mut fast);
    ref_rt.set_system_reduced_motion(false);
    fast.frame(0.0);
    ref_rt.frame(0.0);

    // 1. Direct live leaf opacity patches in O(1) even after a long idle gap (> MAX_GAP).
    for v in [0.65f32, 0.4, 0.22, 0.9] {
        fast.state.leaf.set(v);
        ref_rt.state.leaf.set(v);
        let patched = fast.core_mut().loop_step(5.0).expect("direct live leaf opacity must take loop_step");
        assert_eq!(patched.len(), 1);
        assert!(!fast.animating, "direct live snap returns to resting state");
        ref_rt.frame(5.0);
        assert_instances_byte_eq(&fast, &ref_rt, &format!("live leaf v={v}"));
    }

    // 2. Direct live multi-child panel: 1.0 -> 0.8 falls back once to open KIND_LAYER, then 0.8 -> 0.55 -> 0.3 patch in O(1),
    //    and 0.3 -> 1.0 falls back to un-isolate.
    fast.state.panel.set(0.8);
    ref_rt.state.panel.set(0.8);
    assert_eq!(fast.core_mut().loop_step(1.0 / 60.0), Err("a live value"), "opening KIND_LAYER must repaint");
    fast.frame(1.0 / 60.0);
    ref_rt.frame(1.0 / 60.0);
    assert_instances_byte_eq(&fast, &ref_rt, "live panel open layer");
    for v in [0.55f32, 0.3] {
        fast.state.panel.set(v);
        ref_rt.state.panel.set(v);
        let patched = fast.core_mut().loop_step(1.0 / 60.0).expect("isolated live panel must take loop_step");
        assert_eq!(patched.len(), 1);
        ref_rt.frame(1.0 / 60.0);
        assert_instances_byte_eq(&fast, &ref_rt, &format!("live panel v={v}"));
    }
    fast.state.panel.set(1.0);
    ref_rt.state.panel.set(1.0);
    assert_eq!(fast.core_mut().loop_step(1.0 / 60.0), Err("a live value"), "returning to 1.0 must un-isolate");
    fast.frame(1.0 / 60.0);
    ref_rt.frame(1.0 / 60.0);
    assert_instances_byte_eq(&fast, &ref_rt, "live panel un-isolate");

    // 3. Smoothed live opacity: retarget frame refuses (`a live value`), intermediate spring frames take `loop_step`!
    fast.state.sprung.set(0.2);
    ref_rt.state.sprung.set(0.2);
    assert_eq!(fast.core_mut().loop_step(1.0 / 60.0), Err("a live value"), "retargeting smoothed live must repaint");
    fast.frame(1.0 / 60.0);
    ref_rt.frame(1.0 / 60.0);
    let mut spring_hits = 0usize;
    for step in 0..20 {
        if fast.core_mut().loop_step(1.0 / 60.0).is_ok() {
            spring_hits += 1;
        } else {
            fast.frame(1.0 / 60.0);
        }
        ref_rt.frame(1.0 / 60.0);
        assert_instances_byte_eq(&fast, &ref_rt, &format!("live spring step={step}"));
    }
    assert!(spring_hits >= 10, "expected smoothed live opacity spring frames on loop_step, got {spring_hits}");
}

#[test]
fn loop_step_patches_rigid_scroll_frames_bit_exact() {
    const DT: f64 = 1.0 / 120.0;
    fn view(_: &(), _: &mut Cx<()>) -> El {
        // Interior visible cards (y = 80..240 inside a 340px viewport) plus far-offscreen cards
        // (y = 480..700) so gliding 40px keeps every visible card strictly inside `safe` and every
        // offscreen card strictly offscreen, then gliding further crosses the top clip edge.
        let list = col().w_full().pt(80.0).gap(12.0)
            .child(
                row().key("layer-card").size(260.0, 36.0).px(8.0).gap(6.0).opacity(0.6).fill(rgb(0.2, 0.3, 0.45))
                    .child(el().size(18.0, 18.0).fill(rgb(0.9, 0.4, 0.3)))
                    .child(el().size(48.0, 18.0).fill(rgb(0.3, 0.8, 0.5))),
            )
            .child(
                el().key("round-card").size(260.0, 36.0).clip_rounded(8.0).fill(rgb(0.25, 0.22, 0.35))
                    .child(el().size(60.0, 18.0).fill(rgb(0.85, 0.7, 0.2)).hit()),
            )
            .child(el().key("plain-card").size(260.0, 36.0).fill(rgb(0.18, 0.28, 0.22)))
            .child(el().key("spacer").size(10.0, 260.0))
            .child(el().key("off-1").size(260.0, 40.0).fill(rgb(0.4, 0.2, 0.2)))
            .child(el().key("off-2").size(260.0, 40.0).fill(rgb(0.2, 0.4, 0.2)))
            .child(el().key("off-3").size(260.0, 120.0).fill(rgb(0.2, 0.2, 0.4)));
        col().size(360.0, 380.0).child(
            col().key("vp").size(320.0, 340.0).scroll(ScrollSpec { stick_bottom: false }).child(list),
        )
    }

    for scale in [1.0f32, 2.0f32] {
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

        // 2. Real `loop_step` through rigid band AND across clip edge into ordinary fallback
        //    (verifies PaintKeep invalidation prevents any double-shift on fallback!).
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
            assert_eq!(fast.hit.overlay_hits, ref_rt.hit.overlay_hits, "scale={scale} step={step}: overlay_hits");
            assert_eq!(fast.hit.hits, ref_rt.hit.hits, "scale={scale} step={step}: hits");
        }
        assert!(fast_hits >= 3, "scale={scale}: expected rigid scroll fast frames before clip edge, got {fast_hits}");
        assert!(fell_back, "scale={scale}: expected fallback when scrolling card across clip edge");
    }
}

#[test]
fn loop_step_refuses_unsupported_tracks_live_and_scroll() {
    const DT: f64 = 1.0 / 60.0;

    // 1. LiveText mutation must refuse with "a live value".
    struct LiveTxtState { op: Live<f32>, txt: LiveText }
    fn live_txt_view(s: &LiveTxtState, _: &mut Cx<LiveTxtState>) -> El {
        col().size(240.0, 100.0)
            .child(el().size(60.0, 20.0).fill(rgb(0.3, 0.5, 0.7)).live_opacity(&s.op))
            .child(text("init").live_text(&s.txt))
    }
    let mut rt = Runtime::new(
        LiveTxtState { op: Live::new(0.5), txt: LiveText::new("init") },
        live_txt_view, (240.0, 100.0), Env::new(true, 1.0),
    );
    enable_virtual_loop_step(&mut rt);
    rt.frame(0.0);
    rt.state.txt.set("changed");
    assert_eq!(rt.core_mut().loop_step(DT), Err("a live value"));

    // 2. Non-opacity `prop::OFFSET` track must refuse with "motion: a track".
    fn off_view(x: &f32, _: &mut Cx<f32>) -> El {
        col().size(240.0, 100.0)
            .child(el().key("m").size(40.0, 20.0).offset(*x, 0.0).fill(rgb(0.4, 0.6, 0.8)))
    }
    let mut rt_off = Runtime::new(0.0f32, off_view, (240.0, 100.0), Env::new(true, 1.0));
    enable_virtual_loop_step(&mut rt_off);
    rt_off.frame(0.0);
    rt_off.update(|x, tx| { *x = 80.0; tx.motion(Spring::SMOOTH); });
    rt_off.frame(DT);
    assert_eq!(rt_off.core_mut().loop_step(DT), Err("motion: a track"));

    // 3. Opacity track watched by `on_visible` must refuse.
    fn vis_view(op: &f32, _: &mut Cx<f32>) -> El {
        col().size(200.0, 100.0).child(
            el().key("v").size(60.0, 20.0).opacity(*op).fill(rgb(0.5, 0.5, 0.5))
                .on_visible(|_: &mut f32, _, _| {}),
        )
    }
    let mut rt_vis = Runtime::new(0.3f32, vis_view, (200.0, 100.0), Env::new(true, 1.0));
    enable_virtual_loop_step(&mut rt_vis);
    rt_vis.frame(0.0);
    rt_vis.update(|op, tx| { *op = 0.9; tx.motion_curve(rune_motion::Curve::tween(0.3, rune_motion::Easing::LINEAR)); });
    rt_vis.frame(DT);
    assert_eq!(rt_vis.core_mut().loop_step(DT), Err("motion: a track"));

    // 4. Scroll with `on_scroll_offset` or `scroll_fade` must refuse.
    fn watch_scroll_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 300.0).child(
            col().key("vp").size(260.0, 260.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .on_scroll_offset(|_| {})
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
            col().key("vp").size(260.0, 260.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .scroll_fade(ScrollFade::strength(24.0))
                .child(col().w_full().pt(60.0).child(el().size(100.0, 30.0).fill(rgb(0.3, 0.4, 0.5))).child(el().size(10.0, 500.0))),
        )
    }
    let mut rt_sf = Runtime::new((), fade_scroll_view, (300.0, 300.0), Env::new(true, 1.0));
    enable_virtual_loop_step(&mut rt_sf);
    rt_sf.frame(0.0);
    rt_sf.update(|_, tx| tx.scroll_to("vp", 0.0, 30.0));
    rt_sf.frame(DT);
    assert_eq!(rt_sf.core_mut().loop_step(DT), Err("motion: a scroll"));

    // 5. Direct live opacity crossing <= 0.001 visibility threshold must refuse.
    fn live_op_view(l: &Live<f32>, _: &mut Cx<Live<f32>>) -> El {
        col().size(200.0, 100.0).child(el().size(60.0, 20.0).fill(rgb(0.2, 0.4, 0.8)).live_opacity(l))
    }
    let mut rt_lo = Runtime::new(Live::new(0.5), live_op_view, (200.0, 100.0), Env::new(true, 1.0));
    enable_virtual_loop_step(&mut rt_lo);
    rt_lo.frame(0.0);
    rt_lo.state.set(0.0);
    assert_eq!(rt_lo.core_mut().loop_step(DT), Err("a live value"));
}