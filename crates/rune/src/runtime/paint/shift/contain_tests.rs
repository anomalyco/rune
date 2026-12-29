#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;
use crate::{Color, Cx, El, Env, Live, Runtime, ScrollSpec, TextStyle, col, el, row, text};

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn node_idx_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree
        .find_slot(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node with key {key:?}"))
}

fn resolve_instances<S: 'static>(rt: &Runtime<S>) -> Vec<Instance> {
    let nodes = rt.spatial_nodes();
    rt.instances.iter().map(|&inst| {
        let sid = usize::from(inst.spatial_id());
        let Some(sn) = (sid != 0).then(|| nodes.get(sid)).flatten() else { return inst };
        assert_eq!(sn.opacity, 1.0, "unexpected non-unit spatial opacity");
        let mut out = inst.with_spatial_id(0);
        let [dx, dy] = sn.offset;
        out.rect[0] += dx;
        out.rect[1] += dy;
        let c = inst.clip;
        out.clip = [
            if c[0] <= -9e5 { sn.clip[0] } else { (c[0] + dx).max(sn.clip[0]) },
            if c[1] <= -9e5 { sn.clip[1] } else { (c[1] + dy).max(sn.clip[1]) },
            if c[2] >= 9e5 { sn.clip[2] } else { (c[2] + dx).min(sn.clip[2]) },
            if c[3] >= 9e5 { sn.clip[3] } else { (c[3] + dy).min(sn.clip[3]) },
        ];
        if out.fade == [0; 4] { out.fade = sn.fade; }
        out
    }).collect()
}

fn assert_bit_exact<S: 'static>(copied: &Runtime<S>, fresh: &Runtime<S>, label: &str) {
    let copied_insts = resolve_instances(copied);
    let fresh_insts = resolve_instances(fresh);
    let a = bytemuck::cast_slice::<Instance, u8>(&copied_insts);
    let b = bytemuck::cast_slice::<Instance, u8>(&fresh_insts);
    assert_eq!(a.len(), b.len(), "{label}: instance byte count differs");
    assert_eq!(a, b, "{label}: instances are not byte-identical");

    let pow2 = is_pow2_scale(copied.env.scale);
    let eq_rect = |x: [f32; 4], y: [f32; 4]| near_rect(x, y, x, pow2);
    assert_eq!(copied.hit.hits.len(), fresh.hit.hits.len(), "{label}: hit count differs");
    for (idx, (h1, h2)) in copied.hit.hits.iter().zip(&fresh.hit.hits).enumerate() {
        assert_eq!(h1.0, h2.0, "{label}: hit[{idx}] id differs");
        assert!(eq_rect(h1.1, h2.1), "{label}: hit[{idx}] rect differs: {:?} vs {:?}", h1.1, h2.1);
    }
    assert_eq!(copied.paint.seen, fresh.paint.seen, "{label}: seen differs");
    assert_eq!(copied.paint.drawn.len(), fresh.paint.drawn.len(), "{label}: drawn len differs");
    for (idx, (&d1, &d2)) in copied.paint.drawn.iter().zip(&fresh.paint.drawn).enumerate() {
        let rx = (d1[0] + d1[2]).abs().max((d2[0] + d2[2]).abs());
        let ry = (d1[1] + d1[3]).abs().max((d2[1] + d2[3]).abs());
        assert!(
            near_rect(d1, d2, [d1[0], d1[1], rx, ry], pow2),
            "{label}: drawn[{idx}] differs: {d1:?} vs {d2:?}",
        );
    }
    assert_eq!(copied.paint.inh_scratch.len(), fresh.paint.inh_scratch.len());
    for idx in 0..copied.paint.inh_scratch.len() {
        let c1 = copied.paint.inh_cold_of(&copied.paint.inh_scratch[idx]);
        let c2 = fresh.paint.inh_cold_of(&fresh.paint.inh_scratch[idx]);
        assert_eq!(
            c1.snap_steady.map(f32::to_bits),
            c2.snap_steady.map(f32::to_bits),
            "{label}: snap_steady[{idx}] differs: {:?} vs {:?}",
            c1.snap_steady,
            c2.snap_steady,
        );
        assert_eq!(
            c1.snap_contain.map(f32::to_bits),
            c2.snap_contain.map(f32::to_bits),
            "{label}: snap_contain[{idx}] differs: {:?} vs {:?}",
            c1.snap_contain,
            c2.snap_contain,
        );
    }
}

fn contained_panes_view(_: &(), _: &mut Cx<()>) -> El {
    let origin_pane = col()
        .key("origin-pane")
        .absolute(100.0, 20.0)
        .size(160.0, 180.0)
        .padding(8.0)
        .gap(8.0)
        .fill(rgb(0.14, 0.16, 0.20))
        .border(1.0, rgb(0.32, 0.36, 0.44))
        .paint_contained([0.375, 0.25])
        .child(
            row()
                .key("origin-row-0")
                .size(140.0, 28.0)
                .px(6.0)
                .gap(6.0)
                .fill(rgb(0.20, 0.24, 0.32))
                .on_press(|_: &mut ()| {})
                .child(el().size(14.0, 14.0).fill(rgb(0.9, 0.4, 0.3)))
                .child(text("Origin Pane").font(TextStyle::new(12.0, 400.0)).color(Color::WHITE)),
        )
        .child(
            row()
                .key("origin-row-1")
                .size(140.0, 28.0)
                .px(6.0)
                .fill(rgb(0.18, 0.22, 0.28))
                .child(text("Line Two").font(TextStyle::new(12.0, 400.0)).color(Color::WHITE)),
        );

    let self_pane = col()
        .key("self-pane")
        .absolute(280.0, 20.0)
        .size(150.0, 180.0)
        .padding(8.0)
        .gap(8.0)
        .fill(rgb(0.16, 0.14, 0.20))
        .border(1.0, rgb(0.40, 0.34, 0.48))
        .paint_contained_self()
        .child(
            row()
                .key("self-row-0")
                .size(130.0, 28.0)
                .px(6.0)
                .gap(6.0)
                .fill(rgb(0.24, 0.20, 0.32))
                .on_press(|_: &mut ()| {})
                .child(el().size(14.0, 14.0).fill(rgb(0.3, 0.8, 0.6)))
                .child(text("Self Pane").font(TextStyle::new(12.0, 400.0)).color(Color::WHITE)),
        )
        .child(
            row()
                .key("self-row-1")
                .size(130.0, 28.0)
                .px(6.0)
                .fill(rgb(0.22, 0.18, 0.28))
                .child(text("Sidebar Item").font(TextStyle::new(12.0, 400.0)).color(Color::WHITE)),
        );

    col().size(500.0, 260.0).child(
        col()
            .key("vp")
            .size(500.0, 260.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_x()
            .child(el().size(900.0, 600.0).child(origin_pane).child(self_pane)),
    )
}

#[test]
fn paint_contained_origin_and_self_horizontal_integer_shift_reuses_bit_exact() {
    for scale in [1.0f32, 1.5, 2.0] {
        let mut strict = Runtime::new((), contained_panes_view, (500.0, 260.0), Env::new(true, scale));
        let mut copy = Runtime::new((), contained_panes_view, (500.0, 260.0), Env::new(true, scale));
        let mut fresh = Runtime::new((), contained_panes_view, (500.0, 260.0), Env::new(true, scale));
        #[cfg(debug_assertions)]
        strict.set_paint_keep_strict(true);
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.frame(0.0);
        }
        copy.paint.keep.or_insert().force_copy = true;

        for x in [12.0f32, 24.0, 36.0, 12.0] {
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.update_if(|_, tx| {
                    tx.scroll_to_instant("vp", x, 0.0);
                    false
                });
            }
            strict.frame(1.0 / 60.0);
            copy.frame(1.0 / 60.0);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 60.0);

            assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale} x={x}: strict mismatch");
            #[cfg(debug_assertions)]
            {
                let oi = node_idx_by_key(&strict, "origin-pane");
                let si = node_idx_by_key(&strict, "self-pane");
                assert!(
                    strict.paint.keep.or_init().verify_shift[oi].is_some(),
                    "scale={scale} x={x}: paint_contained pane should shift-reuse on integer horizontal shift",
                );
                assert!(
                    strict.paint.keep.or_init().verify_shift[si].is_some(),
                    "scale={scale} x={x}: paint_contained_self pane should shift-reuse on integer horizontal shift",
                );
            }
            assert!(
                copy.paint.keep.or_init().last_kept >= 8,
                "scale={scale} x={x}: expected >= 8 kept nodes across contained panes, got {}",
                copy.paint.keep.or_init().last_kept,
            );
            assert_bit_exact(&copy, &fresh, &format!("contained_h_shift scale={scale} x={x}"));
        }
    }
}

#[test]
fn paint_contained_non_integer_dx_bails_and_matches_fresh() {
    for (scale, step_x) in [(1.0f32, 12.5f32), (1.5, 1.0)] {
        let mut strict = Runtime::new((), contained_panes_view, (500.0, 260.0), Env::new(true, scale));
        let mut copy = Runtime::new((), contained_panes_view, (500.0, 260.0), Env::new(true, scale));
        let mut fresh = Runtime::new((), contained_panes_view, (500.0, 260.0), Env::new(true, scale));
        #[cfg(debug_assertions)]
        strict.set_paint_keep_strict(true);
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.frame(0.0);
        }
        copy.paint.keep.or_insert().force_copy = true;

        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update_if(|_, tx| {
                tx.scroll_to_instant("vp", step_x, 0.0);
                false
            });
        }
        strict.frame(1.0 / 60.0);
        copy.frame(1.0 / 60.0);
        fresh.paint.keep.or_insert().off_once = true;
        fresh.frame(1.0 / 60.0);

        assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale} step_x={step_x}: strict mismatch");
        #[cfg(debug_assertions)]
        {
            let oi = node_idx_by_key(&strict, "origin-pane");
            let si = node_idx_by_key(&strict, "self-pane");
            assert!(
                strict.paint.keep.or_init().verify_shift[oi].is_none(),
                "scale={scale} step_x={step_x}: non-integer ddx_px must bail on paint_contained pane",
            );
            assert!(
                strict.paint.keep.or_init().verify_shift[si].is_none(),
                "scale={scale} step_x={step_x}: non-integer ddx_px must bail on paint_contained_self pane",
            );
        }
        assert_bit_exact(&copy, &fresh, &format!("non_int_dx scale={scale} step_x={step_x}"));
    }
}

#[test]
fn paint_contained_clip_expansion_exposing_clipped_child_repaints_without_dropping_children() {
    struct State {
        w: Live<f32>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let interior = col()
            .key("interior-pane")
            .absolute(52.0, 20.0)
            .size(90.0, 140.0)
            .fill(rgb(0.16, 0.20, 0.26))
            .paint_contained([0.375, 0.25])
            .child(text("Interior").font(TextStyle::new(12.0, 400.0)).color(Color::WHITE));

        let clipped = el()
            .key("clipped-pane")
            .absolute(160.0, 20.0)
            .size(220.0, 140.0)
            .fill(rgb(0.20, 0.16, 0.24))
            .paint_contained_self()
            .child(
                el().key("always-vis")
                    .absolute(4.0, 10.0)
                    .size(40.0, 24.0)
                    .fill(rgb(0.3, 0.7, 0.5)),
            )
            .child(
                el().key("newly-exposed")
                    .absolute(110.0, 10.0)
                    .size(80.0, 24.0)
                    .fill(rgb(0.9, 0.5, 0.2))
                    .child(text("Revealed").font(TextStyle::new(12.0, 400.0)).color(Color::WHITE)),
            );

        col().size(460.0, 220.0).child(
            col()
                .key("vp")
                .live_width(&s.w)
                .h(200.0)
                .scroll_x()
                .child(el().size(600.0, 180.0).child(interior).child(clipped)),
        )
    }

    let (w_strict, w_copy, w_fresh) = (Live::new(220.0f32), Live::new(220.0f32), Live::new(220.0f32));
    let mut strict = Runtime::new(State { w: w_strict.clone() }, view, (460.0, 220.0), Env::new(true, 1.0));
    let mut copy = Runtime::new(State { w: w_copy.clone() }, view, (460.0, 220.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new(State { w: w_fresh.clone() }, view, (460.0, 220.0), Env::new(true, 1.0));
    #[cfg(debug_assertions)]
    strict.set_paint_keep_strict(true);
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.frame(0.0);
    }
    copy.paint.keep.or_insert().force_copy = true;

    let exposed_idx = node_idx_by_key(&copy, "newly-exposed");
    assert!(!copy.paint.seen[exposed_idx], "newly-exposed child starts clipped outside 220 pt viewport");

    // Expand viewport width to 420 pt while shifting horizontally by 8 px: `clipped-pane` must
    // bail and repaint so `newly-exposed` renders, while strictly-interior `interior-pane` reuses.
    w_strict.set(420.0);
    w_copy.set(420.0);
    w_fresh.set(420.0);
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.update_if(|_, tx| {
            tx.scroll_to_instant("vp", 8.0, 0.0);
            false
        });
    }
    strict.frame(1.0 / 60.0);
    copy.frame(1.0 / 60.0);
    fresh.paint.keep.or_insert().off_once = true;
    fresh.frame(1.0 / 60.0);

    assert_eq!(strict.paint_keep_mismatches(), 0, "clip expansion strict mismatch");
    #[cfg(debug_assertions)]
    {
        let int_idx = node_idx_by_key(&strict, "interior-pane");
        let clip_idx = node_idx_by_key(&strict, "clipped-pane");
        assert!(strict.paint.keep.or_init().verify_shift[int_idx].is_some(), "strictly interior contained pane should shift-reuse");
        assert!(strict.paint.keep.or_init().verify_shift[clip_idx].is_none(), "pane exposing clipped child must bail and repaint");
    }
    assert!(copy.paint.seen[exposed_idx], "newly-exposed child must be painted after clip expansion");
    assert_bit_exact(&copy, &fresh, "clip_expansion_exposing_child");
}

#[test]
fn paint_contained_vertical_shift_and_nested_self_origin_mix_safely_bail() {
    // 1. Vertical shift on `paint_contained` / `paint_contained_self` must safely bail.
    let mut strict = Runtime::new((), contained_panes_view, (500.0, 260.0), Env::new(true, 1.0));
    let mut copy = Runtime::new((), contained_panes_view, (500.0, 260.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new((), contained_panes_view, (500.0, 260.0), Env::new(true, 1.0));
    #[cfg(debug_assertions)]
    strict.set_paint_keep_strict(true);
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.frame(0.0);
    }
    copy.paint.keep.or_insert().force_copy = true;

    for r in [&mut strict, &mut copy, &mut fresh] {
        r.update_if(|_, tx| {
            tx.scroll_to_instant("vp", 0.0, 16.0);
            false
        });
    }
    strict.frame(1.0 / 60.0);
    copy.frame(1.0 / 60.0);
    fresh.paint.keep.or_insert().off_once = true;
    fresh.frame(1.0 / 60.0);

    assert_eq!(strict.paint_keep_mismatches(), 0);
    #[cfg(debug_assertions)]
    {
        let oi = node_idx_by_key(&strict, "origin-pane");
        let si = node_idx_by_key(&strict, "self-pane");
        assert!(strict.paint.keep.or_init().verify_shift[oi].is_none(), "vertical shift must bail on paint_contained");
        assert!(strict.paint.keep.or_init().verify_shift[si].is_none(), "vertical shift must bail on paint_contained_self");
    }
    assert_bit_exact(&copy, &fresh, "vertical_shift_contained_bail");

    // 2. Nested `PaintContain::Origin` inside `PaintContain::SelfOrigin` must safely bail.
    fn nested_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(400.0, 200.0).child(
            col().key("vp").size(400.0, 200.0).scroll_x().child(
                el().size(700.0, 180.0).child(
                    el().key("outer-self")
                        .absolute(80.0, 20.0)
                        .size(160.0, 120.0)
                        .fill(rgb(0.18, 0.20, 0.24))
                        .paint_contained_self()
                        .child(
                            el().key("inner-origin")
                                .absolute(12.0, 12.0)
                                .size(120.0, 80.0)
                                .fill(rgb(0.28, 0.34, 0.42))
                                .paint_contained([20.25, 10.25])
                                .child(el().size(40.0, 20.0).fill(rgb(0.9, 0.7, 0.2))),
                        ),
                ),
            ),
        )
    }

    let mut strict = Runtime::new((), nested_view, (400.0, 200.0), Env::new(true, 1.0));
    let mut copy = Runtime::new((), nested_view, (400.0, 200.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new((), nested_view, (400.0, 200.0), Env::new(true, 1.0));
    #[cfg(debug_assertions)]
    strict.set_paint_keep_strict(true);
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.frame(0.0);
    }
    copy.paint.keep.or_insert().force_copy = true;
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.update_if(|_, tx| {
            tx.scroll_to_instant("vp", 12.0, 0.0);
            false
        });
    }
    strict.frame(1.0 / 60.0);
    copy.frame(1.0 / 60.0);
    fresh.paint.keep.or_insert().off_once = true;
    fresh.frame(1.0 / 60.0);

    assert_eq!(strict.paint_keep_mismatches(), 0);
    #[cfg(debug_assertions)]
    {
        let outer_idx = node_idx_by_key(&strict, "outer-self");
        assert!(strict.paint.keep.or_init().verify_shift[outer_idx].is_none(), "nested Origin inside SelfOrigin must bail");
    }
    assert_bit_exact(&copy, &fresh, "nested_self_origin_mix_bail");
}

#[test]
fn shifted_paint_contained_self_ancestor_reuses_clean_children_bit_exact() {
    fn view(tint: &bool, _: &mut Cx<bool>) -> El {
        let bg = if *tint { rgb(0.26, 0.18, 0.22) } else { rgb(0.16, 0.18, 0.24) };
        col().size(460.0, 220.0).child(
            col().key("vp").size(460.0, 220.0).scroll_x().child(
                el().size(800.0, 200.0).child(
                    col()
                        .key("self-ancestor")
                        .absolute(100.0, 20.0)
                        .size(220.0, 160.0)
                        .padding(8.0)
                        .gap(8.0)
                        .fill(bg)
                        .paint_contained_self()
                        .child(crate::memo("clean-child", 0u64, || {
                            row()
                                .size(190.0, 36.0)
                                .px(8.0)
                                .gap(8.0)
                                .fill(rgb(0.22, 0.28, 0.36))
                                .on_press(|_: &mut bool| {})
                                .child(el().size(16.0, 16.0).fill(rgb(0.4, 0.85, 0.55)))
                                .child(text("Clean Inside SelfOrigin").font(TextStyle::new(12.0, 400.0)).color(Color::WHITE))
                        })),
                ),
            ),
        )
    }

    for scale in [1.0f32, 2.0] {
        let mut strict = Runtime::new(false, view, (460.0, 220.0), Env::new(true, scale));
        let mut copy = Runtime::new(false, view, (460.0, 220.0), Env::new(true, scale));
        let mut fresh = Runtime::new(false, view, (460.0, 220.0), Env::new(true, scale));
        #[cfg(debug_assertions)]
        strict.set_paint_keep_strict(true);
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.frame(0.0);
        }
        copy.paint.keep.or_insert().force_copy = true;

        // Dirty `self-ancestor`'s own fill while scrolling horizontally by an integer pixel delta
        // so `self-ancestor` repaints fresh and shifts `snap_steady[0]` / `snap_contain[0]`,
        // while its clean memoized child `clean-child` shift-reuses with `contain_x_shifted`.
        for (step, (tint, x)) in [(true, 16.0f32), (false, 32.0)].into_iter().enumerate() {
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.update(move |s, tx| {
                    *s = tint;
                    tx.instant();
                    tx.scroll_to_instant("vp", x, 0.0);
                });
            }
            strict.frame(1.0 / 60.0);
            copy.frame(1.0 / 60.0);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 60.0);

            assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale} step={step}: strict mismatch");
            #[cfg(debug_assertions)]
            {
                let ci = node_idx_by_key(&strict, "clean-child");
                let plan = strict.paint.keep.or_init().verify_shift[ci]
                    .expect("clean child inside shifted SelfOrigin ancestor should shift-reuse");
                assert!(plan.contain_x_shifted, "scale={scale} step={step}: expected contain_x_shifted");
            }
            assert!(copy.paint.keep.or_init().last_kept >= 3, "scale={scale} step={step}: expected clean child subtree kept");
            assert_bit_exact(&copy, &fresh, &format!("self_ancestor_shift scale={scale} step={step}"));
        }
    }
}

#[test]
fn settled_snap_layer_horizontal_integer_shift_reuses_and_bails_on_vertical_or_layer_change() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    struct State {
        extra_layer: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let card = crate::memo("layer-card", 0u64, || {
            row()
                .absolute(100.0, 40.0)
                .size(160.0, 40.0)
                .px(8.0)
                .gap(6.0)
                .fill(rgb(0.22, 0.26, 0.34))
                .on_press(|_: &mut State| {})
                .child(el().size(16.0, 16.0).fill(rgb(0.9, 0.6, 0.2)))
                .child(text("In Settled Layer").font(TextStyle::new(12.0, 400.0)).color(Color::WHITE))
        });

        let vp = col()
            .key("vp")
            .absolute(0.0, 0.0)
            .size(400.0, 220.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_x()
            .child(el().key("vp-content").size(800.0, 600.0).child(card));

        // Composed scale 0.5 * 2.0 == 1.0 about the same center opens a real `snap_layer != 0`
        // while keeping `pinh.scale == 1.0` and `anchor == anchor_to` on `layer-card`.
        let unit_layered = el()
            .key("outer-half")
            .absolute(40.0, 20.0)
            .size(400.0, 220.0)
            .origin(0.5, 0.5)
            .scale(0.5)
            .child(
                el().key("inner-double")
                    .absolute(0.0, 0.0)
                    .size(400.0, 220.0)
                    .origin(0.5, 0.5)
                    .scale(2.0)
                    .child(vp),
            );

        let mut root_el = el().size(480.0, 260.0);
        if s.extra_layer {
            root_el = root_el.child(
                el().key("extra-scaled")
                    .absolute(4.0, 4.0)
                    .size(10.0, 10.0)
                    .scale(0.75)
                    .fill(rgb(0.4, 0.4, 0.4)),
            );
        }
        root_el.child(unit_layered)
    }

    let mut strict = Runtime::new(State { extra_layer: false }, view, (480.0, 260.0), Env::new(true, 1.0));
    let mut copy = Runtime::new(State { extra_layer: false }, view, (480.0, 260.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new(State { extra_layer: false }, view, (480.0, 260.0), Env::new(true, 1.0));
    #[cfg(debug_assertions)]
    strict.set_paint_keep_strict(true);
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.frame(0.0);
        for _ in 0..12 {
            r.frame(1.0 / 60.0);
        }
    }
    copy.paint.keep.or_insert().force_copy = true;

    let card_idx = node_idx_by_key(&strict, "layer-card");
    let layer_id = strict.paint.inh_cold_of(&strict.paint.inh_scratch[card_idx]).snap_layer;
    assert_ne!(layer_id, 0, "expected layer-card to sit inside a non-zero snap_layer");

    // 1. Horizontal integer shift inside settled unit-scale snap_layer reuses bit-exact.
    for x in [12.0f32, 24.0] {
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update_if(|_, tx| {
                tx.scroll_to_instant("vp", x, 0.0);
                false
            });
        }
        strict.frame(1.0 / 60.0);
        copy.frame(1.0 / 60.0);
        fresh.paint.keep.or_insert().off_once = true;
        fresh.frame(1.0 / 60.0);

        assert_eq!(strict.paint_keep_mismatches(), 0, "snap_layer h-shift x={x}: strict mismatch");
        #[cfg(debug_assertions)]
        {
            let ci = node_idx_by_key(&strict, "layer-card");
            let plan = strict.paint.keep.or_init().verify_shift[ci]
                .expect("settled snap_layer child should shift-reuse on integer horizontal shift");
            assert_eq!(plan.snap_layer, layer_id);
        }
        assert!(copy.paint.keep.or_init().last_kept >= 3, "snap_layer h-shift x={x}: expected kept nodes");
        assert_bit_exact(&copy, &fresh, &format!("snap_layer_h_shift x={x}"));
    }

    // 2. Vertical shift inside snap_layer != 0 must safely bail.
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.update_if(|_, tx| {
            tx.scroll_to_instant("vp", 24.0, 16.0);
            false
        });
    }
    strict.frame(1.0 / 60.0);
    copy.frame(1.0 / 60.0);
    fresh.paint.keep.or_insert().off_once = true;
    fresh.frame(1.0 / 60.0);

    assert_eq!(strict.paint_keep_mismatches(), 0, "snap_layer v-shift: strict mismatch");
    #[cfg(debug_assertions)]
    {
        let ci = node_idx_by_key(&strict, "layer-card");
        assert!(strict.paint.keep.or_init().verify_shift[ci].is_none(), "vertical shift in snap_layer != 0 must bail");
    }
    assert_bit_exact(&copy, &fresh, "snap_layer_v_shift_bail");

    // 3. Changing `snap_layer` handle while shifting horizontally must safely bail.
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.update(|s, tx| {
            s.extra_layer = true;
            tx.instant();
            tx.scroll_to_instant("vp", 36.0, 16.0);
        });
    }
    strict.frame(1.0 / 60.0);
    copy.frame(1.0 / 60.0);
    fresh.paint.keep.or_insert().off_once = true;
    fresh.frame(1.0 / 60.0);

    assert_eq!(strict.paint_keep_mismatches(), 0, "snap_layer changed: strict mismatch");
    #[cfg(debug_assertions)]
    {
        let ci = node_idx_by_key(&strict, "layer-card");
        assert_ne!(strict.paint.inh_cold_of(&strict.paint.inh_scratch[ci]).snap_layer, layer_id);
        assert!(strict.paint.keep.or_init().verify_shift[ci].is_none(), "changed snap_layer must bail");
    }
    assert_bit_exact(&copy, &fresh, "snap_layer_changed_bail");
}

#[test]
fn paint_contained_half_quantum_zero_crossing_bails_and_matches_fresh() {
    // At 1x, `0.4921875` (`31.5 / 64`) quantizes via `f32::round()` (ties away from zero) to
    // `+0.5`, while shifting by `-1 px` produces `-0.5078125` (`-32.5 / 64`) which quantizes to
    // `-0.515625` instead of `-0.5`. An uncentered child at `x = 120` therefore snaps `121 -> 119`
    // under fresh paint (`-2 px` instead of `-1 px`), so both the containment root and its child
    // must bail out of shifted `PaintKeep` reuse and repaint identically to fresh paint.
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(400.0, 200.0).child(
            col().key("vp").size(400.0, 200.0).scroll_x().child(
                el().size(700.0, 180.0).child(
                    el().key("half-q-pane")
                        .absolute(60.0, 20.0)
                        .size(200.0, 120.0)
                        .fill(rgb(0.16, 0.18, 0.24))
                        .paint_contained([0.4921875, 0.0])
                        .child(
                            el().key("uncentered-child")
                                .absolute(60.0, 20.0)
                                .size(40.0, 20.0)
                                .fill(Color::BLACK.alpha(0.9)),
                        ),
                ),
            ),
        )
    }

    let mut strict = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
    let mut copy = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
    #[cfg(debug_assertions)]
    strict.set_paint_keep_strict(true);
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.frame(0.0);
    }
    copy.paint.keep.or_insert().force_copy = true;

    let child_x = |rt: &Runtime<()>| {
        rt.instances
            .iter()
            .find(|q| q.kind() == Some(crate::render::Kind::Rect) && (q.rect[2] - 40.0).abs() < 0.5 && (q.fill[3] - 0.9).abs() < 0.02)
            .expect("uncentered-child rect instance")
            .rect[0]
    };
    assert_eq!(child_x(&fresh), 121.0, "pre-shift child at x=120 snaps to 121 under origin 0.4921875");

    for (step, (scroll_x, expected_x)) in [(1.0f32, 119.0f32), (0.0, 121.0)].into_iter().enumerate() {
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update_if(|_, tx| {
                tx.scroll_to_instant("vp", scroll_x, 0.0);
                false
            });
        }
        strict.frame(1.0 / 60.0);
        copy.frame(1.0 / 60.0);
        fresh.paint.keep.or_insert().off_once = true;
        fresh.frame(1.0 / 60.0);

        assert_eq!(strict.paint_keep_mismatches(), 0, "step={step}: strict mismatch");
        #[cfg(debug_assertions)]
        {
            let pi = node_idx_by_key(&strict, "half-q-pane");
            let ci = node_idx_by_key(&strict, "uncentered-child");
            assert!(
                strict.paint.keep.or_init().verify_shift[pi].is_none(),
                "step={step}: half-quantum zero-crossing pane must bail",
            );
            assert!(
                strict.paint.keep.or_init().verify_shift[ci].is_none(),
                "step={step}: half-quantum zero-crossing child must bail",
            );
        }
        assert_eq!(child_x(&fresh), expected_x, "step={step}: fresh child snapped x");
        assert_eq!(child_x(&copy), expected_x, "step={step}: copied child must match fresh snapped x without 1px drift");
        assert_bit_exact(&copy, &fresh, &format!("half_quantum_zero_crossing step={step}"));
    }
}

#[test]
fn flat_rect_edge_straddling_card_reuses_shift_while_rounded_layered_and_shadow_cards_repaint() {
    fn edge_cards_view(_: &(), _: &mut Cx<()>) -> El {
        // Place the scrollport at y = 80..240 so straddling the top edge (y = 80) stays strictly
        // positive (avoiding the y = 0 sign-flip guard) and exercises both top and bottom edges.
        let flat_card = el()
            .key("flat-edge-card")
            .absolute(10.0, 20.0)
            .size(100.0, 120.0)
            .radius(8.0)
            .fill(rgb(0.18, 0.24, 0.34))
            .border(1.0, rgb(0.35, 0.45, 0.60))
            .child(
                el().key("flat-edge-media")
                    .absolute(8.0, 8.0)
                    .size(84.0, 104.0)
                    .radius(4.0)
                    .fill(rgb(0.45, 0.62, 0.85)),
            );

        let rounded_card = el()
            .key("rounded-edge-card")
            .absolute(120.0, 20.0)
            .size(100.0, 120.0)
            .clip_rounded(10.0)
            .fill(rgb(0.28, 0.18, 0.26))
            .child(
                el().absolute(8.0, 8.0)
                    .size(84.0, 104.0)
                    .fill(rgb(0.80, 0.42, 0.56)),
            );

        let layered_card = el()
            .key("layered-edge-card")
            .absolute(230.0, 20.0)
            .size(100.0, 120.0)
            .opacity(0.65)
            .fill(rgb(0.16, 0.28, 0.22))
            .child(
                el().absolute(8.0, 8.0)
                    .size(84.0, 50.0)
                    .fill(rgb(0.30, 0.72, 0.52)),
            )
            .child(
                el().absolute(8.0, 62.0)
                    .size(84.0, 50.0)
                    .fill(rgb(0.22, 0.56, 0.40)),
            );

        // Large opaque shadow-bearing card triggers clip-dependent band splitting (`bands.rs`).
        let shadow_card = el()
            .key("shadow-edge-card")
            .absolute(340.0, 20.0)
            .size(110.0, 120.0)
            .fill(rgb(0.24, 0.24, 0.28))
            .shadow(1.0, 8.0, Color::BLACK);

        // Flat card initially straddling the bottom clip edge (content y = 160..280; at scroll
        // y = 40 -> screen y = 200..320 straddling y = 240), then scrolling up into full view.
        let bottom_reentry_card = el()
            .key("bottom-reentry-card")
            .absolute(10.0, 160.0)
            .size(100.0, 100.0)
            .radius(6.0)
            .fill(rgb(0.20, 0.30, 0.42))
            .child(
                el().key("bottom-reentry-media")
                    .absolute(6.0, 6.0)
                    .size(88.0, 88.0)
                    .fill(rgb(0.55, 0.72, 0.90)),
            );

        col()
            .size(480.0, 320.0)
            .child(el().size(480.0, 80.0).fill(rgb(0.10, 0.10, 0.12)))
            .child(
                col()
                    .key("vp")
                    .size(480.0, 160.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        el().size(480.0, 800.0)
                            .child(flat_card)
                            .child(rounded_card)
                            .child(layered_card)
                            .child(shadow_card)
                            .child(bottom_reentry_card),
                    ),
            )
    }

    for scale in [1.0f32, 1.5, 2.0] {
        let mut strict = Runtime::new((), edge_cards_view, (480.0, 320.0), Env::new(true, scale));
        let mut copy = Runtime::new((), edge_cards_view, (480.0, 320.0), Env::new(true, scale));
        let mut fresh = Runtime::new((), edge_cards_view, (480.0, 320.0), Env::new(true, scale));
        #[cfg(debug_assertions)]
        strict.set_paint_keep_strict(true);

        // Start scrolled at y = 40: top row straddles screen y = 80 (screen y = 60..180);
        // bottom_reentry_card straddles screen y = 240 (screen y = 200..300).
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.frame(0.0);
            r.update_if(|_, tx| {
                tx.scroll_to_instant("vp", 0.0, 40.0);
                false
            });
            r.frame(1.0 / 60.0);
        }
        copy.paint.keep.or_insert().force_copy = true;

        // Steps 56 -> 72 -> 48 keep top row straddling y = 80; step 116 moves bottom_reentry_card
        // from bottom-edge straddling (screen y = 192..292) cleanly into full visibility (124..224).
        for y in [56.0f32, 72.0, 48.0, 116.0] {
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.update_if(|_, tx| {
                    tx.scroll_to_instant("vp", 0.0, y);
                    false
                });
            }
            strict.frame(1.0 / 60.0);
            copy.frame(1.0 / 60.0);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 60.0);

            assert_eq!(
                strict.paint_keep_mismatches(),
                0,
                "scale={scale} y={y}: edge-straddling shift must stay bit-exact under strict verification"
            );
            #[cfg(debug_assertions)]
            {
                let flat_idx = node_idx_by_key(&strict, "flat-edge-card");
                let round_idx = node_idx_by_key(&strict, "rounded-edge-card");
                let layer_idx = node_idx_by_key(&strict, "layered-edge-card");
                let shadow_idx = node_idx_by_key(&strict, "shadow-edge-card");
                let bottom_idx = node_idx_by_key(&strict, "bottom-reentry-card");
                if y < 100.0 {
                    let plan = strict.paint.keep.or_init().verify_shift[flat_idx]
                        .expect("flat rectangular edge-straddling card must reuse PaintKeep::shift");
                    assert!(
                        plan.edge_clipped,
                        "scale={scale} y={y}: flat card straddling scrollport edge must use edge_clipped shift"
                    );
                    assert!(
                        strict.paint.keep.or_init().verify_shift[round_idx].is_none(),
                        "scale={scale} y={y}: rounded-clipped edge-straddling card must repaint conservatively"
                    );
                    assert!(
                        strict.paint.keep.or_init().verify_shift[layer_idx].is_none(),
                        "scale={scale} y={y}: layered edge-straddling card must repaint conservatively"
                    );
                    assert!(
                        strict.paint.keep.or_init().verify_shift[shadow_idx].is_none(),
                        "scale={scale} y={y}: shadow-bearing edge-straddling card must repaint conservatively"
                    );
                }
                let bottom_plan = strict.paint.keep.or_init().verify_shift[bottom_idx]
                    .expect("flat card straddling/re-entering bottom edge must reuse PaintKeep::shift");
                assert!(
                    bottom_plan.edge_clipped,
                    "scale={scale} y={y}: bottom-edge straddling / re-entry transition must use edge_clipped shift"
                );
            }
            let expected_clip = [0.0, 80.0 * scale, 480.0 * scale, 240.0 * scale];
            let bottom_copy_idx = node_idx_by_key(&copy, "bottom-reentry-card");
            let rec = copy.paint.keep.or_init().recs[bottom_copy_idx];
            let rec_inst = rec.inst(&copy.paint.keep.or_init().rec_extras);
            assert!(rec_inst[1] > rec_inst[0]);
            for q in &copy.instances[rec_inst[0] as usize..rec_inst[1] as usize] {
                assert_eq!(
                    q.clip, expected_clip,
                    "scale={scale} y={y}: shifted bottom-reentry card must keep exact scrollport clip"
                );
            }
            assert_bit_exact(&copy, &fresh, &format!("flat_edge_clip scale={scale} y={y}"));
        }
    }
}
#[test]
fn deep_scrolled_exiting_subtree_reuses_descendants_during_stationary_fade() {
    const DT: f64 = 1.0 / 60.0;
    let _sp = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn view(open: &bool, _: &mut Cx<bool>) -> El {
        let body = if *open {
            col().key("viewer").size(320.0, 240.0).scroll(ScrollSpec { stick_bottom: false })
                .transition(crate::Transition::opacity())
                .child(
                    col().key("md_root").w(300.0)
                        .child(el().key("top-off").size(280.0, 20.0).fill(rgb(0.3, 0.3, 0.4)).hit())
                        .child(el().key("spacer").size(280.0, 250_000.0))
                        .child(el().key("hairline").size(280.0, 0.25).fill(rgb(0.4, 0.4, 0.4)))
                        .children((0..8).map(|i| {
                            row().key(format!("r-{i}")).size(280.0, 24.0).fill(rgb(0.2, 0.25, 0.35)).hit()
                                .child(el().size(12.0, 8.0).fill(Color::WHITE))
                        }))
                        .child(el().key("tail").size(280.0, 400.0)),
                )
        } else {
            col().key("start").size(320.0, 240.0).child(el().key("st").size(16.0, 16.0).fill(Color::BLACK))
        };
        col().key("root").size(320.0, 240.0).child(body)
    }

    let step = |strict: &mut Runtime<bool>, copy: &mut Runtime<bool>, fresh: &mut Runtime<bool>, dt: f64| {
        strict.frame(dt);
        copy.frame(dt);
        fresh.paint.keep.or_insert().off_once = true;
        fresh.frame(dt);
    };

    for scale in [1.0_f32, 1.25_f32] {
        let make = |strict: bool, copies: bool| {
            let mut rt = Runtime::new(true, view, (320.0, 240.0), Env::new(true, scale));
            rt.set_system_reduced_motion(false);
            if strict { rt.set_paint_keep_strict(true); }
            if copies { rt.set_paint_keep_copies(true); }
            rt
        };
        let (mut strict, mut copy, mut fresh) = (make(true, false), make(false, true), make(false, false));
        step(&mut strict, &mut copy, &mut fresh, 0.0);
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update(|_, tx| { tx.instant(); tx.scroll_to_instant_f64("viewer", 0.0, 250_000.2); });
        }
        for _ in 0..4 { step(&mut strict, &mut copy, &mut fresh, DT); }

        let vi0 = node_idx_by_key(&copy, "viewer");
        let v_end0 = copy.paint.keep.or_init().recs[vi0].end_from(vi0);
        let viewer_ids: Vec<_> = (vi0..v_end0).map(|i| copy.tree.node(i).id).collect();
        let mi0 = node_idx_by_key(&copy, "md_root");
        assert!(copy.paint.inh_scratch[mi0].dy.abs() > 65_536.0, "scale={scale}: expected dy past 65536 pt, got {}", copy.paint.inh_scratch[mi0].dy);
        let r0_id = copy.tree.node(node_idx_by_key(&copy, "r-0")).id;
        assert!(copy.hit.hits.iter().any(|(id, _)| *id == r0_id), "scale={scale}: r-0 must hit at bottom");

        for r in [&mut strict, &mut copy, &mut fresh] { r.update(|open, _| *open = false); }
        let mut copied_frames = 0usize;
        #[cfg(debug_assertions)]
        let mut reused_frames = 0usize;
        for f in 0..40 {
            step(&mut strict, &mut copy, &mut fresh, DT);
            assert!(!copy.scene.exiting().is_empty(), "scale={scale} f={f}: viewer exited before reuse");
            assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale} f={f}: strict mismatch");
            let label = format!("deep_exit_fade scale={scale} f={f}");
            assert_bit_exact(&copy, &fresh, &label);
            super::tests::assert_matches_fresh(&mut copy, &mut fresh, &label);
            assert!(copy.hit.hits.iter().all(|(id, _)| !viewer_ids.contains(id)), "{label}: stale exiting hit");
            let vi = node_idx_by_key(&copy, "viewer");
            let mi = node_idx_by_key(&copy, "md_root");
            let m_end = copy.paint.keep.or_init().recs[mi].end_from(mi);
            for idx in mi..m_end {
                let (ch, fh) = (copy.paint.inh_scratch[idx], fresh.paint.inh_scratch[idx]);
                assert_eq!(ch.opacity.to_bits(), fh.opacity.to_bits(), "{label}: opacity[{idx}]");
                assert!(copy.paint.inh_mod_of(&ch).eq_bits(fresh.paint.inh_mod_of(&fh)), "{label}: inh_mod[{idx}]");
                let (cc, fc) = (copy.paint.inh_cold_of(&ch), fresh.paint.inh_cold_of(&fh));
                assert!(f64_same(cc.scroll_dy_err, fc.scroll_dy_err), "{label}: scroll_dy_err[{idx}]");
                assert!(f64_same(cc.scroll_rigid_err, fc.scroll_rigid_err), "{label}: scroll_rigid_err[{idx}]");
            }
            let vh = copy.paint.inh_scratch[vi];
            if f >= 1 && vh.opacity > contain::EFF_OPACITY_MIN && vh.opacity < 0.99 && copy.paint_keep_last_kept() >= m_end - mi {
                copied_frames += 1;
            }
            #[cfg(debug_assertions)]
            if f >= 1 && strict.paint.keep.or_init().verify_shift[node_idx_by_key(&strict, "md_root")]
                .is_some_and(|p| p.eff_opacity_base_xor != 0 && !p.has_scroll_err)
            {
                reused_frames += 1;
            }
            if copied_frames >= 3 { break; }
        }
        assert!(copied_frames >= 1, "scale={scale}: expected PaintKeep reuse during deep-scrolled exit fade");
        #[cfg(debug_assertions)]
        assert!(reused_frames >= 1, "scale={scale}: expected stationary eff_opacity plan without has_scroll_err");
    }
}
