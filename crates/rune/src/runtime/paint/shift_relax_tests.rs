#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;
use crate::{Color, Cx, El, Env, Live, Runtime, ScrollSpec, TextStyle, WheelEvent, col, el, row, text};
use crate::render::{KIND_LAYER, KIND_LAYER_END};

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn assert_bit_exact<S: 'static>(rt: &Runtime<S>, fresh: &Runtime<S>, label: &str) {
    let a = bytemuck::cast_slice::<Instance, u8>(&rt.instances);
    let b = bytemuck::cast_slice::<Instance, u8>(&fresh.instances);
    assert_eq!(a.len(), b.len(), "{label}: instance byte count differs");
    assert_eq!(a, b, "{label}: instances are not byte-identical");

    let pow2 = is_pow2_scale(rt.env.scale);
    let eq = |x: [f32; 4], y: [f32; 4]| {
        if pow2 { x == y } else { (0..4).all(|k| (x[k] - y[k]).abs() <= 1e-4) }
    };
    assert_eq!(rt.hit.hits.len(), fresh.hit.hits.len(), "{label}: hit count differs");
    for (idx, (h1, h2)) in rt.hit.hits.iter().zip(&fresh.hit.hits).enumerate() {
        assert_eq!(h1.0, h2.0, "{label}: hit[{idx}] id differs");
        assert!(eq(h1.1, h2.1), "{label}: hit[{idx}] rect differs: {:?} vs {:?}", h1.1, h2.1);
    }
    assert_eq!(rt.hit.overlay_hits.len(), fresh.hit.overlay_hits.len(), "{label}: overlay_hits len differs");
    for (idx, (&o1, &o2)) in rt.hit.overlay_hits.iter().zip(&fresh.hit.overlay_hits).enumerate() {
        assert!(eq(o1, o2), "{label}: overlay_hits[{idx}] differs: {o1:?} vs {o2:?}");
    }
    assert_eq!(rt.hit.wheel_hits.len(), fresh.hit.wheel_hits.len(), "{label}: wheel_hits len differs");
    assert_eq!(rt.paint.seen, fresh.paint.seen, "{label}: seen differs");
    assert_eq!(rt.paint.drawn.len(), fresh.paint.drawn.len(), "{label}: drawn len differs");
    for (idx, (&d1, &d2)) in rt.paint.drawn.iter().zip(&fresh.paint.drawn).enumerate() {
        assert!(eq(d1, d2), "{label}: drawn[{idx}] differs: {d1:?} vs {d2:?}");
    }
}

fn check_scroll_parity<S: 'static>(
    mut make: impl FnMut() -> S,
    view: fn(&S, &mut Cx<S>) -> El,
    scales: &[f32],
    expect_kept: bool,
    label: &str,
) {
    for &scale in scales {
        let mut rt = Runtime::new(make(), view, (420.0, 420.0), Env::new(true, scale));
        let mut fresh = Runtime::new(make(), view, (420.0, 420.0), Env::new(true, scale));
        for r in [&mut rt, &mut fresh] {
            r.frame(0.0);
            r.update(|_, tx| tx.scroll_to_y("vp", 60.0));
            for _ in 0..90 { r.frame(1.0 / 120.0); }
        }
        // Phase 1: debug check_shifted oracle across scroll steps.
        let mut verified = 0usize;
        for step in 0..6 {
            let delta = if step < 3 { -4.0 } else { 4.0 };
            rt.wheel(200.0, 200.0, delta);
            rt.frame(1.0 / 120.0);
            verified = verified.max(rt.paint.keep.or_init().last_kept);
            assert_eq!(rt.paint_keep_mismatches(), 0, "{label} scale={scale} step={step}: verify mismatch");
        }
        // Phase 2: force actual copy execution and compare against unskipped fresh paint.
        for r in [&mut rt, &mut fresh] {
            r.update(|_, tx| tx.scroll_to_y("vp", 60.0));
            for _ in 0..90 { r.frame(1.0 / 120.0); }
        }
        rt.paint.keep.or_insert().force_copy = true;
        let mut copied = 0usize;
        for step in 0..10 {
            let delta = if step < 5 { -4.0 } else { 4.0 };
            rt.wheel(200.0, 200.0, delta);
            rt.frame(1.0 / 120.0);
            fresh.wheel(200.0, 200.0, delta);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 120.0);
            copied = copied.max(rt.paint.keep.or_init().last_kept);
            assert_bit_exact(&rt, &fresh, &format!("{label} scale={scale} step={step}"));
        }
        if expect_kept {
            assert!(verified > 0, "{label} scale={scale}: expected debug-verified shift reuse, got 0");
            assert!(copied > 0, "{label} scale={scale}: expected force_copy shift reuse, got 0");
        }
    }
}

#[test]
fn shift_reuses_isolated_kind_layer_rows_bit_exact() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut list = col().w_full().gap(8.0).py(20.0);
        for i in 0..24 {
            let card = if i % 3 == 0 {
                // Multi-child opacity layer (stays open as KIND_LAYER .. KIND_LAYER_END).
                row()
                    .key(format!("layer-{i}"))
                    .size(340.0, 32.0)
                    .px(8.0)
                    .gap(6.0)
                    .opacity(0.6)
                    .fill(rgb(0.18, 0.22, 0.30))
                    .child(el().size(18.0, 18.0).fill(rgb(0.9, 0.4, 0.3)))
                    .child(text(format!("row-{i}")).font(TextStyle::new(12.0, 400.0)))
            } else if i % 3 == 1 {
                // layer_opacity with 2 own paints (fill + text) -> isolated KIND_LAYER.
                el()
                    .key(format!("lo-{i}"))
                    .size(340.0, 32.0)
                    .layer_opacity(0.55)
                    .fill(rgb(0.14, 0.18, 0.22))
                    .child(el().size(14.0, 14.0).fill(rgb(0.3, 0.8, 0.5)))
                    .child(el().size(14.0, 14.0).fill(rgb(0.4, 0.5, 0.9)))
            } else {
                // Single-child opacity layer (folded by end_layer).
                el()
                    .key(format!("fold-{i}"))
                    .size(340.0, 32.0)
                    .opacity(0.75)
                    .child(el().size(120.0, 16.0).fill(rgb(0.5, 0.6, 0.7)))
            };
            list = list.child(card);
        }
        col().size(420.0, 420.0).child(
            col().key("vp").size(400.0, 380.0).scroll(ScrollSpec { stick_bottom: false }).child(list),
        )
    }

    let mut probe = Runtime::new((), view, (420.0, 420.0), Env::new(true, 1.0));
    probe.frame(0.0);
    assert!(probe.instances.iter().any(|q| q.params[1] == KIND_LAYER), "expected open KIND_LAYER");
    assert!(probe.instances.iter().any(|q| q.params[1] == KIND_LAYER_END), "expected KIND_LAYER_END");

    check_scroll_parity(|| (), view, &[1.0, 1.25, 1.5, 2.0], true, "kind_layer");
}

#[test]
fn shift_reuses_overlay_hits_bit_exact() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut list = col().w_full().gap(8.0).py(20.0);
        for i in 0..20 {
            let item = row()
                .key(format!("hit-{i}"))
                .size(320.0, 30.0)
                .clip_soft(0.0)
                .fill(rgb(0.2, 0.24, 0.28))
                .hit()
                .child(el().size(80.0, 20.0).fill(rgb(0.4, 0.7, 0.9)).hit());
            list = list.child(item);
        }
        col().size(420.0, 420.0).child(
            col().key("vp").size(400.0, 380.0).scroll(ScrollSpec { stick_bottom: false }).child(list),
        )
    }

    let mut probe = Runtime::new((), view, (420.0, 420.0), Env::new(true, 1.0));
    probe.frame(0.0);
    assert!(!probe.hit.overlay_hits.is_empty(), "expected El::hit() to populate overlay_hits");

    check_scroll_parity(|| (), view, &[1.0, 1.5, 2.0], true, "overlay_hits");
}

#[test]
fn shift_reuses_clip_radius_corners_nested_and_dirty_child_bit_exact() {
    struct State {
        tint_row: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut list = col().w_full().gap(10.0).py(20.0);
        for i in 0..20 {
            let accent = if i == 4 && s.tint_row { rgb(0.95, 0.25, 0.25) } else { rgb(0.25, 0.55, 0.85) };
            let card = if i % 2 == 0 {
                // Uniform clip_rounded with nested clip_rounded and truncated text (rounded_isolate).
                row()
                    .key(format!("rnd-{i}"))
                    .size(320.0, 36.0)
                    .px(6.0)
                    .gap(6.0)
                    .clip_rounded(8.0)
                    .fill(rgb(0.16, 0.18, 0.22))
                    .child(
                        el().key(format!("inner-{i}"))
                            .size(28.0, 24.0)
                            .clip_rounded(4.0)
                            .fill(accent),
                    )
                    .child(
                        col().w(140.0).child(
                            text(format!("rounded-card-label-number-{i:03}-overflow"))
                                .font(TextStyle::new(12.0, 400.0))
                                .truncate(),
                        ),
                    )
            } else {
                // Mixed per-corner clip_corners + El::hit() overlay hit inside rounded clip.
                el()
                    .key(format!("mix-{i}"))
                    .size(320.0, 36.0)
                    .clip_corners([4.0, 12.0, 8.0, 2.0])
                    .fill(rgb(0.22, 0.20, 0.26))
                    .child(el().size(60.0, 20.0).fill(rgb(0.8, 0.6, 0.2)).hit())
            };
            list = list.child(card);
        }
        col().size(420.0, 420.0).child(
            col().key("vp").size(400.0, 380.0).scroll(ScrollSpec { stick_bottom: false }).child(list),
        )
    }

    check_scroll_parity(|| State { tint_row: false }, view, &[1.0, 1.5, 2.0], true, "clip_rounded");

    // Verify shifted `InhCold::rounded` mask stays exact when a child inside the shifted card
    // later repaints dirty without shifting its parent again.
    let mut rt = Runtime::new(State { tint_row: false }, view, (420.0, 420.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new(State { tint_row: false }, view, (420.0, 420.0), Env::new(true, 1.0));
    for r in [&mut rt, &mut fresh] {
        r.set_wheel_glide(false);
        r.frame(0.0);
        r.update(|_, tx| tx.scroll_to_y("vp", 48.0));
        for _ in 0..90 { r.frame(1.0 / 120.0); }
    }
    rt.paint.keep.or_insert().force_copy = true;
    rt.wheel_event(WheelEvent::new(0.0, -8.0).at(200.0, 200.0).notch(true));
    rt.frame(1.0 / 120.0);
    fresh.wheel_event(WheelEvent::new(0.0, -8.0).at(200.0, 200.0).notch(true));
    fresh.paint.keep.or_insert().off_once = true;
    fresh.frame(1.0 / 120.0);
    assert!(rt.paint.keep.or_init().last_kept > 0, "rounded cards must shift-reuse before child mutation");
    assert_bit_exact(&rt, &fresh, "rounded before child dirty");

    rt.update(|s, _| s.tint_row = true);
    rt.frame(1.0 / 120.0);
    fresh.update(|s, _| s.tint_row = true);
    fresh.paint.keep.or_insert().off_once = true;
    fresh.frame(1.0 / 120.0);
    assert_bit_exact(&rt, &fresh, "rounded after child dirty repaint");
}

#[test]
fn shift_reuses_isolated_layer_inside_outer_rounded_scroll_viewport() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut list = col().w_full().gap(8.0).py(24.0);
        for i in 0..20 {
            list = list.child(
                row()
                    .key(format!("r-{i}"))
                    .size(300.0, 28.0)
                    .opacity(0.65)
                    .fill(rgb(0.2, 0.3, 0.4))
                    .child(el().size(16.0, 16.0).fill(rgb(0.9, 0.8, 0.2)))
                    .child(el().size(40.0, 16.0).fill(rgb(0.3, 0.9, 0.6))),
            );
        }
        col().size(420.0, 420.0).child(
            col()
                .key("vp")
                .size(380.0, 380.0)
                .clip_rounded(14.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }
    check_scroll_parity(|| (), view, &[1.0, 2.0], true, "layer_in_outer_rounded_vp");
}

#[test]
fn shift_reclip_with_inner_layer_preserves_no_clip() {
    struct State {
        w: Live<f32>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut list = col().w_full().gap(8.0).py(20.0);
        for i in 0..16 {
            list = list.child(
                row()
                    .key(format!("card-{i}"))
                    .size(200.0, 30.0)
                    .opacity(0.6)
                    .fill(rgb(0.2, 0.25, 0.35))
                    .child(el().size(20.0, 20.0).fill(rgb(0.8, 0.3, 0.4)))
                    .child(el().size(50.0, 20.0).fill(rgb(0.3, 0.7, 0.8))),
            );
        }
        col().size(420.0, 420.0).child(
            col()
                .key("vp")
                .live_width(&s.w)
                .h(360.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    let (w_strict, w_rt, w_fresh) = (Live::new(360.0f32), Live::new(360.0f32), Live::new(360.0f32));
    let mut strict = Runtime::new(State { w: w_strict.clone() }, view, (420.0, 420.0), Env::new(true, 1.0));
    let mut rt = Runtime::new(State { w: w_rt.clone() }, view, (420.0, 420.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new(State { w: w_fresh.clone() }, view, (420.0, 420.0), Env::new(true, 1.0));
    strict.set_paint_keep_strict(true);
    for r in [&mut strict, &mut rt, &mut fresh] {
        r.set_wheel_glide(false);
        r.frame(0.0);
    }
    rt.paint.keep.or_insert().force_copy = true;
    for step in 1..=6 {
        let next_w = 360.0 - step as f32 * 8.0;
        w_strict.set(next_w);
        w_rt.set(next_w);
        w_fresh.set(next_w);
        for r in [&mut strict, &mut rt, &mut fresh] {
            r.wheel_event(WheelEvent::new(0.0, -3.0).at(150.0, 150.0).notch(true));
        }
        strict.frame(1.0 / 120.0);
        rt.frame(1.0 / 120.0);
        fresh.paint.keep.or_insert().off_once = true;
        fresh.frame(1.0 / 120.0);
        assert_eq!(strict.paint_keep_mismatches(), 0, "step={step}: strict verify mismatch");
        #[cfg(debug_assertions)]
        {
            let card_idx = node_idx_by_key(&strict, "card-1");
            let plan = strict.paint.keep.or_init().verify_shift[card_idx]
                .unwrap_or_else(|| panic!("step={step}: visible flush-left card-1 must receive a shift plan"));
            assert!(plan.mode == ShiftMode::Visible, "step={step}: card-1 must shift in ShiftMode::Visible");
            assert!(plan.clip_changed, "step={step}: card-1 shift plan must record clip_changed");
            assert_ne!(plan.flags & HAS_LAYER, 0, "step={step}: card-1 shift plan must carry HAS_LAYER");
        }
        assert!(rt.paint.keep.or_init().last_kept > 0, "step={step}: expected reclip+shift reuse with KIND_LAYER");
        assert_bit_exact(&rt, &fresh, &format!("reclip_layer step={step}"));
    }
}

#[test]
fn shift_still_refuses_cutout_scaled_truncate_fade_and_nested_outer_rounded() {
    // 1. Cutout circle must still refuse shift.
    fn cutout_view(_: &(), _: &mut Cx<()>) -> El {
        let mut list = col().w_full().gap(8.0).py(20.0);
        for i in 0..8 {
            list = list.child(
                el().key(format!("cut-{i}"))
                    .size(200.0, 36.0)
                    .fill(rgb(0.3, 0.3, 0.4))
                    .cutout_circle([20.0, 18.0], 4.0, 8.0),
            );
        }
        col().size(420.0, 420.0).child(
            col().key("vp").size(380.0, 360.0).scroll(ScrollSpec { stick_bottom: false }).child(list),
        )
    }
    check_scroll_parity(|| (), cutout_view, &[1.0], false, "cutout_refusal");

    // 2. Scaled ancestor (`pinh.scale != 1.0`) must still refuse shift and match fresh paint.
    fn scaled_view(_: &(), _: &mut Cx<()>) -> El {
        let mut list = col().w_full().gap(8.0).py(20.0).scale(1.25);
        for i in 0..10 {
            list = list.child(el().key(format!("sc-{i}")).size(200.0, 28.0).fill(rgb(0.4, 0.5, 0.6)));
        }
        col().size(420.0, 420.0).child(
            col().key("vp").size(380.0, 360.0).scroll(ScrollSpec { stick_bottom: false }).child(list),
        )
    }
    check_scroll_parity(|| (), scaled_view, &[1.0], false, "scaled_refusal");

    // 3. `clip_rounded` combined with `truncate_fade` must stay refused to guard `inside_rounded`.
    fn fade_round_view(_: &(), _: &mut Cx<()>) -> El {
        let mut list = col().w_full().gap(8.0).py(20.0);
        for i in 0..12 {
            list = list.child(
                col().key(format!("fr-{i}"))
                    .size(160.0, 30.0)
                    .clip_rounded(8.0)
                    .fill(rgb(0.2, 0.2, 0.25))
                    .child(text(format!("very-long-faded-label-overflow-{i}")).font(TextStyle::new(12.0, 400.0)).truncate_fade()),
            );
        }
        col().size(420.0, 420.0).child(
            col().key("vp").size(380.0, 360.0).scroll(ScrollSpec { stick_bottom: false }).child(list),
        )
    }
    check_scroll_parity(|| (), fade_round_view, &[1.0], false, "truncate_fade_round_refusal");

    // 4. `clip_rounded` inside an outer rounded scroll viewport must stay refused and exact.
    fn nested_outer_round_view(_: &(), _: &mut Cx<()>) -> El {
        let mut list = col().w_full().gap(8.0).py(24.0);
        for i in 0..12 {
            list = list.child(
                el().key(format!("nr-{i}"))
                    .size(200.0, 30.0)
                    .clip_rounded(6.0)
                    .fill(rgb(0.25, 0.35, 0.45)),
            );
        }
        col().size(420.0, 420.0).child(
            col().key("vp").size(380.0, 360.0).clip_rounded(12.0).scroll(ScrollSpec { stick_bottom: false }).child(list),
        )
    }
    check_scroll_parity(|| (), nested_outer_round_view, &[1.0], false, "nested_outer_round_refusal");

    // 5. Blurred `KIND_LAYER` (`params[2] > 0`) must stay refused so overhanging children inside
    //    the blur cannot escape `safe`.
    fn blurred_layer_view(_: &(), _: &mut Cx<()>) -> El {
        let mut list = col().w_full().gap(12.0).py(24.0);
        for i in 0..10 {
            list = list.child(
                row().key(format!("blur-{i}")).size(200.0, 30.0).blur(6.0).fill(rgb(0.2, 0.3, 0.4))
                    .child(el().size(40.0, 20.0).fill(rgb(0.9, 0.5, 0.2))),
            );
        }
        col().size(420.0, 420.0).child(
            col().key("vp").size(380.0, 360.0).scroll(ScrollSpec { stick_bottom: false }).child(list),
        )
    }
    check_scroll_parity(|| (), blurred_layer_view, &[1.0], false, "blurred_layer_refusal");
}

#[test]
fn shift_reuses_clipped_child_inside_isolated_layer_inh_clips_exact() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut list = col().w_full().gap(10.0).py(24.0);
        for i in 0..16 {
            list = list.child(
                row().key(format!("iso-{i}")).size(300.0, 34.0).opacity(0.6).fill(rgb(0.2, 0.22, 0.3))
                    .child(col().size(90.0, 24.0).clip_soft(0.0).child(el().size(60.0, 18.0).fill(rgb(0.8, 0.4, 0.3))))
                    .child(el().size(40.0, 18.0).fill(rgb(0.3, 0.7, 0.5))),
            );
        }
        col().size(420.0, 420.0).child(
            col().key("vp").size(380.0, 360.0).scroll(ScrollSpec { stick_bottom: false }).child(list),
        )
    }
    check_scroll_parity(|| (), view, &[1.0, 1.5, 2.0], true, "clipped_child_in_iso_layer");
}

#[cfg(debug_assertions)]
fn node_idx_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node with key {key:?}"))
}

#[test]
fn shift_reuses_settled_children_when_hover_owner_row_grows_and_guards_group_hidden() {
    struct State {
        tail_h: Live<f32>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut msg = col().key("msg").w(340.0).hover_group().gap(6.0);
        for i in 0..6 {
            msg = msg.child(
                row()
                    .key(format!("b{i}"))
                    .size(300.0, 28.0)
                    .px(6.0)
                    .gap(6.0)
                    .fill(rgb(0.18, 0.22, 0.28))
                    .child(el().size(18.0, 16.0).fill(rgb(0.4, 0.7, 0.9)))
                    .child(text(format!("settled-{i}")).font(TextStyle::new(12.0, 400.0))),
            );
        }
        msg = msg
            .child(
                el().key("hidden-action")
                    .size(60.0, 20.0)
                    .fill(rgb(0.9, 0.4, 0.3))
                    .group_opacity(0.0, 1.0)
                    .on_press(|_: &mut State| {}),
            )
            .child(
                el().key("tail")
                    .w(300.0)
                    .live_height(&s.tail_h)
                    .fill(rgb(0.25, 0.35, 0.45)),
            );
        col().size(380.0, 300.0).child(
            col()
                .key("vp")
                .size(360.0, 260.0)
                .scroll(ScrollSpec { stick_bottom: true })
                .child(msg),
        )
    }

    for scale in [1.0f32, 2.0] {
        let h_strict = Live::new(20.0f32);
        let h_copy = Live::new(20.0f32);
        let h_fresh = Live::new(20.0f32);
        let mut strict = Runtime::new(State { tail_h: h_strict.clone() }, view, (380.0, 300.0), Env::new(true, scale));
        let mut copy = Runtime::new(State { tail_h: h_copy.clone() }, view, (380.0, 300.0), Env::new(true, scale));
        let mut fresh = Runtime::new(State { tail_h: h_fresh.clone() }, view, (380.0, 300.0), Env::new(true, scale));
        strict.set_paint_keep_strict(true);
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.frame(0.0);
        }
        copy.paint.keep.or_insert().force_copy = true;

        // First step grows downward with ddy == 0 (not yet overflowing viewport); later steps
        // overflow and shift y0 upward under stick_bottom while group_rect[3] stays pinned.
        let mut saw_zero_dy_reuse = false;
        let mut saw_stick_bottom_reuse = false;
        for (step, next_h) in [28.0f32, 60.0, 80.0, 100.0, 120.0].into_iter().enumerate() {
            h_strict.set(next_h);
            h_copy.set(next_h);
            h_fresh.set(next_h);
            strict.frame(1.0 / 120.0);
            copy.frame(1.0 / 120.0);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 120.0);

            assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale} step={step}: verify mismatch");
            #[cfg(debug_assertions)]
            {
                let hidden_idx = node_idx_by_key(&strict, "hidden-action");
                assert!(
                    strict.paint.keep.or_init().verify_shift[hidden_idx].is_none(),
                    "scale={scale} step={step}: INNER_GROUP_HIDDEN child must not shift when group_rect resizes"
                );
                if step == 0 {
                    let b0_idx = node_idx_by_key(&strict, "b0");
                    assert!(
                        strict.paint.keep.or_init().verify_shift[b0_idx].is_some(),
                        "scale={scale}: settled child b0 must shift-reuse at ddy == 0"
                    );
                }
                if step >= 2 {
                    let reused_named = ["b3", "b4", "b5"].into_iter().any(|k| {
                        let idx = node_idx_by_key(&strict, k);
                        strict.paint.keep.or_init().verify_shift[idx].is_some()
                    });
                    assert!(reused_named, "scale={scale} step={step}: expected settled child b3..b5 to shift-reuse under stick_bottom");
                }
            }
            assert_bit_exact(&copy, &fresh, &format!("hover_group_grow scale={scale} step={step}"));
            assert_eq!(copy.paint.inh_scratch.len(), fresh.paint.inh_scratch.len());
            for idx in 0..copy.paint.inh_scratch.len() {
                let c1 = copy.paint.inh_cold_of(&copy.paint.inh_scratch[idx]).group_rect;
                let c2 = fresh.paint.inh_cold_of(&fresh.paint.inh_scratch[idx]).group_rect;
                assert_eq!(c1, c2, "scale={scale} step={step} node={idx}: group_rect diverged after copy_shifted");
            }
            if step == 0 && copy.paint.keep.or_init().last_kept > 0 {
                saw_zero_dy_reuse = true;
            }
            if step >= 2 && copy.paint.keep.or_init().last_kept > 0 {
                saw_stick_bottom_reuse = true;
            }
        }
        assert!(saw_zero_dy_reuse, "scale={scale}: settled children must reuse when outer group_rect grows at ddy == 0");
        assert!(saw_stick_bottom_reuse, "scale={scale}: settled children must reuse when hover_owner grows under stick_bottom");
    }
}

#[test]
fn shift_refuses_stationary_outer_group_rect_with_overflowing_group_hidden_child() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 200.0).child(
            col()
                .key("outer-grp")
                .size(260.0, 80.0)
                .hover_group()
                .child(
                    col()
                        .key("vp")
                        .absolute(0.0, 0.0)
                        .size(260.0, 140.0)
                        .scroll(ScrollSpec { stick_bottom: false })
                        .child(
                            col()
                                .w_full()
                                .child(el().size(200.0, 70.0))
                                .child(
                                    el().key("hidden-btn")
                                        .size(120.0, 20.0)
                                        .fill(rgb(0.9, 0.4, 0.3))
                                        .group_opacity(0.0, 1.0)
                                        .on_press(|_: &mut ()| {}),
                                )
                                .child(
                                    el().key("plain")
                                        .size(120.0, 20.0)
                                        .fill(rgb(0.3, 0.7, 0.9)),
                                )
                                .child(el().size(200.0, 120.0)),
                        ),
                ),
        )
    }

    for scale in [1.0f32, 2.0] {
        let mut strict = Runtime::new((), view, (300.0, 200.0), Env::new(true, scale));
        let mut copy = Runtime::new((), view, (300.0, 200.0), Env::new(true, scale));
        let mut fresh = Runtime::new((), view, (300.0, 200.0), Env::new(true, scale));
        strict.set_paint_keep_strict(true);
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.set_wheel_glide(false);
            r.frame(0.0);
        }
        copy.paint.keep.or_insert().force_copy = true;

        // Wheel at y=100 (inside vp 0..140, outside outer-grp 0..80) so outer-grp stays unhovered
        // while hidden-btn scrolls from 70..90 -> 65..85 across outer_group_rect's bottom edge 80.
        for step in 0..3 {
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.wheel_event(WheelEvent::new(0.0, -5.0).at(130.0, 100.0).notch(true));
            }
            strict.frame(1.0 / 120.0);
            copy.frame(1.0 / 120.0);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 120.0);

            assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale} step={step}: verify mismatch");
            #[cfg(debug_assertions)]
            {
                let hidden_idx = node_idx_by_key(&strict, "hidden-btn");
                assert!(
                    strict.paint.keep.or_init().verify_shift[hidden_idx].is_none(),
                    "scale={scale} step={step}: stationary outer_group_rect must refuse INNER_GROUP_HIDDEN child under scroll"
                );
                let plain_idx = node_idx_by_key(&strict, "plain");
                assert!(
                    strict.paint.keep.or_init().verify_shift[plain_idx].is_some(),
                    "scale={scale} step={step}: non-hidden sibling under stationary outer_group_rect should still shift"
                );
            }
            assert_bit_exact(&copy, &fresh, &format!("stationary_group_hidden scale={scale} step={step}"));
        }
    }
}

#[test]
fn shift_reuses_clear_children_when_soft_fade_clip_and_origin_move() {
    struct State {
        h: Live<f32>,
        tint: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let accent = if s.tint { rgb(0.9, 0.3, 0.2) } else { rgb(0.3, 0.7, 0.9) };
        col().size(420.0, 420.0).child(
            col()
                .key("soft")
                .w(360.0)
                .live_height(&s.h)
                .clip_soft(20.0)
                .px(48.0)
                .py(64.0)
                .gap(8.0)
                .child(
                    row()
                        .key("c0")
                        .size(240.0, 24.0)
                        .fill(rgb(0.18, 0.22, 0.30))
                        .child(text("clear-0").font(TextStyle::new(12.0, 400.0))),
                )
                .child(
                    row()
                        .key("c1")
                        .size(240.0, 24.0)
                        .fill(accent)
                        .child(text("clear-1").font(TextStyle::new(12.0, 400.0))),
                )
                .child(
                    col()
                        .key("c-clip")
                        .size(240.0, 24.0)
                        .clip_soft(0.0)
                        .fill(rgb(0.24, 0.28, 0.36)),
                )
                .child(el().size(240.0, 80.0))
                .child(
                    el().key("c-fade")
                        .size(240.0, 24.0)
                        .fill(rgb(0.6, 0.5, 0.3)),
                )
                .child(el().size(240.0, 120.0))
                .child(
                    col()
                        .key("off-clip")
                        .size(240.0, 24.0)
                        .clip_soft(0.0)
                        .fill(rgb(0.4, 0.3, 0.5)),
                ),
        )
    }

    for scale in [1.0f32, 2.0] {
        let h_strict = Live::new(300.0f32);
        let h_copy = Live::new(300.0f32);
        let h_fresh = Live::new(300.0f32);
        let mut strict = Runtime::new(State { h: h_strict.clone(), tint: false }, view, (420.0, 420.0), Env::new(true, scale));
        let mut copy = Runtime::new(State { h: h_copy.clone(), tint: false }, view, (420.0, 420.0), Env::new(true, scale));
        let mut fresh = Runtime::new(State { h: h_fresh.clone(), tint: false }, view, (420.0, 420.0), Env::new(true, scale));
        strict.set_paint_keep_strict(true);
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.frame(0.0);
        }
        copy.paint.keep.or_insert().force_copy = true;

        for (step, next_h) in [320.0f32, 340.0, 300.0, 290.0].into_iter().enumerate() {
            h_strict.set(next_h);
            h_copy.set(next_h);
            h_fresh.set(next_h);
            strict.frame(1.0 / 120.0);
            copy.frame(1.0 / 120.0);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 120.0);

            assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale} step={step}: verify mismatch");
            #[cfg(debug_assertions)]
            {
                let c0_idx = node_idx_by_key(&strict, "c0");
                let c1_idx = node_idx_by_key(&strict, "c1");
                let c_clip_idx = node_idx_by_key(&strict, "c-clip");
                let c_fade_idx = node_idx_by_key(&strict, "c-fade");
                let off_clip_idx = node_idx_by_key(&strict, "off-clip");
                assert!(strict.paint.keep.or_init().verify_shift[c0_idx].is_some(), "scale={scale} step={step}: c0 must shift-reuse");
                assert!(strict.paint.keep.or_init().verify_shift[c1_idx].is_some(), "scale={scale} step={step}: c1 must shift-reuse");
                assert!(strict.paint.keep.or_init().verify_shift[c_clip_idx].is_none(), "scale={scale} step={step}: INNER_CLIP child must not shift when fade_origin moves");
                if next_h <= 290.0 {
                    assert!(strict.paint.keep.or_init().verify_shift[c_fade_idx].is_none(), "scale={scale} step={step}: child inside fade band must not shift");
                }
                assert!(!strict.paint.seen[off_clip_idx], "scale={scale} step={step}: off-clip must stay offscreen");
                assert!(strict.paint.keep.or_init().verify_shift[off_clip_idx].is_none(), "scale={scale} step={step}: offscreen INNER_CLIP child must not shift when fade_origin moves");
            }
            assert!(copy.paint.keep.or_init().last_kept > 0, "scale={scale} step={step}: clear children inside soft fade must shift-reuse");
            assert_bit_exact(&copy, &fresh, &format!("soft_fade_resize scale={scale} step={step}"));
            for idx in 0..copy.paint.inh_scratch.len() {
                let c1 = copy.paint.inh_cold_of(&copy.paint.inh_scratch[idx]);
                let c2 = fresh.paint.inh_cold_of(&fresh.paint.inh_scratch[idx]);
                assert_eq!(c1.fade_origin, c2.fade_origin, "scale={scale} step={step} node={idx}: fade_origin diverged");
                assert_eq!(c1.paint_fade_origin, c2.paint_fade_origin, "scale={scale} step={step} node={idx}: paint_fade_origin diverged");
            }
        }

        // Subsequent dirty child repaint after shifted copy must still match fresh paint.
        copy.update(|s, _| s.tint = true);
        copy.frame(1.0 / 120.0);
        fresh.update(|s, _| s.tint = true);
        fresh.paint.keep.or_insert().off_once = true;
        fresh.frame(1.0 / 120.0);
        assert_bit_exact(&copy, &fresh, &format!("soft_fade_dirty_child scale={scale}"));
    }
}

#[test]
fn shift_reuses_offscreen_rounded_and_isolated_rows_in_offscreen_mode() {
    fn list_view(outer_rounded: bool) -> fn(&(), &mut Cx<()>) -> El {
        fn build_list(outer_rounded: bool) -> El {
            let mut list = col().w_full().gap(8.0).py(16.0);
            for i in 0..24 {
                let card = if i % 2 == 0 {
                    row()
                        .key(format!("off-rnd-{i}"))
                        .size(320.0, 32.0)
                        .px(6.0)
                        .gap(6.0)
                        .clip_rounded(10.0)
                        .opacity(0.65)
                        .fill(rgb(0.18, 0.22, 0.28))
                        .child(el().size(20.0, 16.0).fill(rgb(0.85, 0.4, 0.3)))
                        .child(el().size(40.0, 16.0).fill(rgb(0.3, 0.75, 0.55)))
                } else {
                    el().key(format!("off-mix-{i}"))
                        .size(320.0, 32.0)
                        .clip_corners([4.0, 12.0, 8.0, 2.0])
                        .fill(rgb(0.22, 0.26, 0.34))
                };
                list = list.child(card);
            }
            let mut vp = col().key("vp").size(360.0, 240.0).scroll(ScrollSpec { stick_bottom: false });
            if outer_rounded {
                vp = vp.clip_rounded(12.0);
            }
            col().size(380.0, 260.0).child(vp.child(list))
        }
        if outer_rounded {
            |_: &(), _: &mut Cx<()>| build_list(true)
        } else {
            |_: &(), _: &mut Cx<()>| build_list(false)
        }
    }

    for outer_rounded in [false, true] {
        let view = list_view(outer_rounded);
        for scale in [1.0f32, 1.5, 2.0] {
            let mut strict = Runtime::new((), view, (380.0, 260.0), Env::new(true, scale));
            let mut copy = Runtime::new((), view, (380.0, 260.0), Env::new(true, scale));
            let mut fresh = Runtime::new((), view, (380.0, 260.0), Env::new(true, scale));
            strict.set_paint_keep_strict(true);
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.frame(0.0);
                r.update(|_, tx| tx.scroll_to_y("vp", 80.0));
                for _ in 0..90 { r.frame(1.0 / 120.0); }
            }
            copy.paint.keep.or_insert().force_copy = true;

            #[cfg(debug_assertions)]
            let mut saw_offscreen_round_plan = false;
            for step in 0..10 {
                let delta = if step < 4 { -4.0 } else if step < 8 { -40.0 } else { 40.0 };
                for r in [&mut strict, &mut copy, &mut fresh] {
                    r.wheel(180.0, 120.0, delta);
                }
                strict.frame(1.0 / 120.0);
                copy.frame(1.0 / 120.0);
                fresh.paint.keep.or_insert().off_once = true;
                fresh.frame(1.0 / 120.0);

                assert_eq!(strict.paint_keep_mismatches(), 0, "outer={outer_rounded} scale={scale} step={step}: verify mismatch");
                assert_bit_exact(&copy, &fresh, &format!("offscreen_round outer={outer_rounded} scale={scale} step={step}"));
                #[cfg(debug_assertions)]
                if (0..strict.tree.nodes.len()).any(|idx| {
                    !strict.paint.seen[idx]
                        && (strict.tree.nodes[idx].vis.clip_radius.is_some()
                            || strict.tree.nodes[idx].vis.clip_corners.is_some())
                        && strict.paint.keep.or_init().verify_shift[idx]
                            .is_some_and(|p| p.mode == ShiftMode::Offscreen)
                }) {
                    saw_offscreen_round_plan = true;
                }
            }
            #[cfg(debug_assertions)]
            assert!(
                saw_offscreen_round_plan,
                "outer={outer_rounded} scale={scale}: expected at least one offscreen rounded row to use ShiftMode::Offscreen"
            );
        }
    }
}

#[test]
fn reclip_fade_origin_gate_and_shift_rec_invariants() {
    assert_eq!(std::mem::size_of::<ShiftRec>(), 48);
    // ShiftRec deduplicated origin side-table preserves bit-exact [f32; 4] including -0.0.
    let mut origins = Vec::new();
    assert_eq!(super::intern_shift_origin(&mut origins, [0.0; 4]), 0);
    assert!(origins.is_empty());
    let neg_zero = [-0.0f32, 0.0, 0.0, 0.0];
    let id_nz = super::intern_shift_origin(&mut origins, neg_zero);
    assert_eq!(id_nz, 1, "-0.0 must not collapse onto +0.0 sentinel 0");
    assert_eq!(super::resolve_shift_origin(&origins, id_nz).map(f32::to_bits), neg_zero.map(f32::to_bits));
    let o1 = [12.5, -240.25, 12.5, -240.25];
    let id1 = super::intern_shift_origin(&mut origins, o1);
    assert_eq!(id1, 2);
    assert_eq!(super::intern_shift_origin(&mut origins, o1), id1, "identical origin deduplicates");
    assert_eq!(super::resolve_shift_origin(&origins, id1).map(f32::to_bits), o1.map(f32::to_bits));
    let existing = ANY_SEEN | SHIFT_VIS | SHIFT_OFF | INNER_CLIP | INNER_HOVER | CLIP_HIT | HAS_HIT
        | HAS_LAYER | INNER_ROUND | HAS_TEXT_FADE | SELF_LAYER;
    assert_eq!(existing & INNER_GROUP_HIDDEN, 0);

    let old_c = [0.0, 0.0, 300.0, 260.0];
    let new_c = [0.0, 0.0, 300.0, 280.0];
    let mut pcold = InhCold {
        fade: [0.0, 0.0, 0.0, 20.0],
        paint_fade: [0.0, 0.0, 0.0, 20.0],
        fade_origin: new_c,
        paint_fade_origin: new_c,
        ..InhCold::DEFAULT
    };

    // Matching clip[e] == origin[e] on both frames without inner clip/layer is allowed.
    assert!(!super::super::reclip::blocked_by_mask_or_fade(&pcold, (old_c, new_c), (old_c, new_c), (old_c, old_c), true));
    // Inner clip or layer still blocks moving fade origins.
    assert!(super::super::reclip::blocked_by_mask_or_fade(&pcold, (old_c, new_c), (old_c, new_c), (old_c, old_c), false));
    // Non-zero distance (clip clipped past origin) blocks.
    let clipped_new = [0.0, 0.0, 300.0, 270.0];
    assert!(super::super::reclip::blocked_by_mask_or_fade(&pcold, (old_c, clipped_new), (old_c, clipped_new), (old_c, old_c), true));
    // Orthogonal non-faded edge (X) moving with inner clip stays allowed when fade origin is stationary.
    let old_x = [0.0, 0.0, 280.0, 280.0];
    assert!(!super::super::reclip::blocked_by_mask_or_fade(&pcold, (old_x, new_c), (old_x, new_c), (new_c, new_c), false));
    // Inherited rounded mask always blocks.
    pcold.rounded = Some((new_c, [8.0; 4]));
    assert!(super::super::reclip::blocked_by_mask_or_fade(&pcold, (old_c, new_c), (old_c, new_c), (old_c, old_c), true));
}
