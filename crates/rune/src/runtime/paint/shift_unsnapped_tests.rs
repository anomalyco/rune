#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;
use crate::{Color, Cx, Env, Runtime, ScrollSpec, col, el};

fn assert_drawn_and_instances_match<S: 'static>(copied: &Runtime<S>, fresh: &Runtime<S>, label: &str) {
    let a = bytemuck::cast_slice::<Instance, u8>(&copied.instances);
    let b = bytemuck::cast_slice::<Instance, u8>(&fresh.instances);
    assert_eq!(a, b, "{label}: instances differ");
    assert_eq!(copied.paint.seen, fresh.paint.seen, "{label}: seen differs");
    assert_eq!(copied.paint.drawn_scale, fresh.paint.drawn_scale, "{label}: drawn_scale differs");
    assert_eq!(copied.paint.drawn.len(), fresh.paint.drawn.len(), "{label}: drawn len differs");
    for (idx, (&d1, &d2)) in copied.paint.drawn.iter().zip(&fresh.paint.drawn).enumerate() {
        let path = &copied.tree.nodes[idx].path;
        assert_eq!(d1, d2, "{label}: drawn[{idx}] ({path}) differs: {d1:?} vs {d2:?}");
    }
}

fn dot_idx<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree.nodes.iter().position(|n| n.named(key)).expect("named node exists")
}

#[test]
fn offscreen_pixel_snap_false_scroll_at_4_3_scale_matches_fresh() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let view = |_: &(), _: &mut Cx<()>| {
        col()
            .key("scroll")
            .size(240.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                el().size(240.0, 900.0).child(
                    el().key("dot")
                        .pixel_snap(false)
                        .absolute(26.125, 506.125)
                        .size(1.75, 1.75)
                        .radius(0.42)
                        .fill(Color::WHITE)
                        .opacity(0.64),
                ),
            )
    };

    for scale in [1.0f32, 1.25, 4.0 / 3.0, 1.5, 5.0 / 3.0, 2.0] {
        let mut strict = Runtime::new((), view, (240.0, 200.0), Env::new(true, scale));
        let mut copy = Runtime::new((), view, (240.0, 200.0), Env::new(true, scale));
        let mut fresh = Runtime::new((), view, (240.0, 200.0), Env::new(true, scale));
        #[cfg(debug_assertions)]
        strict.set_paint_keep_strict(true);
        copy.paint.keep.or_insert().force_copy = true;

        for r in [&mut strict, &mut copy, &mut fresh] {
            r.frame(0.0);
            r.update_if(|_, tx| {
                tx.scroll_to_instant("scroll", 0.0, 117.75);
                false
            });
        }
        strict.frame(1.0 / 60.0);
        copy.frame(1.0 / 60.0);
        fresh.paint.keep.or_insert().off_once = true;
        fresh.frame(1.0 / 60.0);

        assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale}: strict mismatch");
        assert!(copy.paint.keep.or_init().last_kept > 0, "scale={scale}: off-screen dot should shift-copy");
        assert_drawn_and_instances_match(&copy, &fresh, &format!("repro3263 scale={scale}"));

        if (scale - 4.0 / 3.0).abs() < 1e-6 {
            let i = dot_idx(&copy, "dot");
            let y = copy.paint.drawn[i][1];
            assert!((y - 388.37503).abs() < 1e-4, "expected unsnapped ~388.37503, got {y}");
            assert_ne!(y, rune_motion::snap::grid(y, scale), "4/3 unsnapped dot must not snap onto 1/64 px grid");
        }
    }
}

#[test]
fn offscreen_pixel_snap_false_non_dyadic_multi_step_scroll_matches_fresh() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let view = |_: &(), _: &mut Cx<()>| {
        col()
            .key("scroll")
            .size(240.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                el().size(240.0, 4000.0)
                    .child(
                        el().key("frac")
                            .pixel_snap(false)
                            .absolute(26.13, 2384.07)
                            .size(1.73, 1.37)
                            .fill(Color::WHITE),
                    )
                    .child(
                        el().key("deep")
                            .pixel_snap(false)
                            .absolute(13.37, 3234.567)
                            .size(2.19, 3.11)
                            .fill(Color::WHITE),
                    ),
            )
    };

    for scale in [1.0f32, 1.25, 4.0 / 3.0, 1.5, 2.0] {
        let mut strict = Runtime::new((), view, (240.0, 200.0), Env::new(true, scale));
        let mut copy = Runtime::new((), view, (240.0, 200.0), Env::new(true, scale));
        let mut fresh = Runtime::new((), view, (240.0, 200.0), Env::new(true, scale));
        #[cfg(debug_assertions)]
        strict.set_paint_keep_strict(true);
        copy.paint.keep.or_insert().force_copy = true;
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.frame(0.0);
        }

        let mut max_kept = 0usize;
        for step in 0..20 {
            let target = if step < 10 { (step as f32 + 1.0) * 117.75 } else { (19 - step) as f32 * 117.75 };
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.update_if(|_, tx| {
                    tx.scroll_to_instant("scroll", 0.0, target);
                    false
                });
            }
            strict.frame(1.0 / 60.0);
            copy.frame(1.0 / 60.0);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 60.0);
            max_kept = max_kept.max(copy.paint.keep.or_init().last_kept);
            assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale} step={step}: strict mismatch");
            assert_drawn_and_instances_match(&copy, &fresh, &format!("multi-step scale={scale} step={step}"));
        }
        assert!(max_kept >= 2, "scale={scale}: off-screen unsnapped nodes should shift-copy");
    }
}

#[test]
fn offscreen_mixed_snapped_and_unsnapped_subtree_and_clip_match_fresh() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let view = |_: &(), _: &mut Cx<()>| {
        col()
            .key("scroll")
            .size(240.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                el().size(240.0, 1200.0).child(
                    // Snapped off-screen container holding both snapped and unsnapped subtrees.
                    el().key("off-group")
                        .absolute(10.125, 500.125)
                        .size(200.0, 200.0)
                        .child(
                            el().key("snapped-child")
                                .absolute(4.125, 6.125)
                                .size(20.0, 10.0)
                                .fill(Color::WHITE),
                        )
                        .child(
                            el().key("unsnapped-parent")
                                .pixel_snap(false)
                                .clip_soft(0.0)
                                .absolute(16.125, 6.125)
                                .size(40.0, 40.0)
                                .child(
                                    el().key("inherited-unsnapped")
                                        .absolute(3.13, 5.17)
                                        .size(1.75, 1.75)
                                        .fill(Color::WHITE),
                                ),
                        ),
                ),
            )
    };

    for scale in [1.0f32, 1.25, 4.0 / 3.0, 1.5, 2.0] {
        let mut strict = Runtime::new((), view, (240.0, 200.0), Env::new(true, scale));
        let mut copy = Runtime::new((), view, (240.0, 200.0), Env::new(true, scale));
        let mut fresh = Runtime::new((), view, (240.0, 200.0), Env::new(true, scale));
        #[cfg(debug_assertions)]
        strict.set_paint_keep_strict(true);
        copy.paint.keep.or_insert().force_copy = true;
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.frame(0.0);
            r.update_if(|_, tx| {
                tx.scroll_to_instant("scroll", 0.0, 117.75);
                false
            });
        }
        strict.frame(1.0 / 60.0);
        copy.frame(1.0 / 60.0);
        fresh.paint.keep.or_insert().off_once = true;
        fresh.frame(1.0 / 60.0);

        assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale}: strict mismatch");
        assert!(copy.paint.keep.or_init().last_kept >= 4, "scale={scale}: mixed off-screen subtree should shift-copy");
        assert_drawn_and_instances_match(&copy, &fresh, &format!("mixed scale={scale}"));

        // Verify snapped child stays on 1/64 px grid while unsnapped descendants do not at 4/3 scale.
        if (scale - 4.0 / 3.0).abs() < 1e-6 {
            let si = dot_idx(&copy, "snapped-child");
            let sy = copy.paint.drawn[si][1];
            assert_eq!(sy, rune_motion::snap::grid(sy, scale), "snapped child must stay on 1/64 px grid");
            let ui = dot_idx(&copy, "inherited-unsnapped");
            let uy = copy.paint.drawn[ui][1];
            assert_ne!(uy, rune_motion::snap::grid(uy, scale), "inherited unsnapped grandchild must not snap");
        }
    }
}

#[test]
fn onscreen_pixel_snap_false_and_snapped_companions_match_fresh() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let view = |_: &(), _: &mut Cx<()>| {
        col()
            .key("scroll")
            .size(240.0, 400.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                el().size(240.0, 900.0)
                    .child(
                        el().key("onscreen-unsnapped")
                            .pixel_snap(false)
                            .absolute(26.125, 220.125)
                            .size(1.75, 1.75)
                            .radius(0.42)
                            .fill(Color::WHITE)
                            .opacity(0.64),
                    )
                    .child(
                        el().key("onscreen-snapped")
                            .absolute(80.125, 220.125)
                            .size(40.0, 20.0)
                            .fill(Color::WHITE),
                    ),
            )
    };

    for scale in [1.0f32, 1.25, 4.0 / 3.0, 1.5, 2.0] {
        let mut strict = Runtime::new((), view, (240.0, 400.0), Env::new(true, scale));
        let mut copy = Runtime::new((), view, (240.0, 400.0), Env::new(true, scale));
        let mut fresh = Runtime::new((), view, (240.0, 400.0), Env::new(true, scale));
        #[cfg(debug_assertions)]
        strict.set_paint_keep_strict(true);
        copy.paint.keep.or_insert().force_copy = true;
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.frame(0.0);
            r.update_if(|_, tx| {
                tx.scroll_to_instant("scroll", 0.0, 60.25);
                false
            });
        }
        strict.frame(1.0 / 60.0);
        copy.frame(1.0 / 60.0);
        fresh.paint.keep.or_insert().off_once = true;
        fresh.frame(1.0 / 60.0);

        assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale}: strict mismatch");
        assert!(copy.paint.keep.or_init().last_kept >= 1, "scale={scale}: onscreen snapped companion should shift-copy");
        assert_drawn_and_instances_match(&copy, &fresh, &format!("onscreen companions scale={scale}"));
    }
}
