use super::*;
use crate::{Color, Cx, El, Env, Live, Runtime, ScrollSpec, col, el, oklch, row, text};

fn idx_of<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node key `{key}`"))
}

fn assert_parity<S: 'static>(kept: &Runtime<S>, fresh: &Runtime<S>, label: &str) {
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&kept.core().instances),
        bytemuck::cast_slice::<Instance, u8>(&fresh.core().instances),
        "{label}: instances differ from fresh paint",
    );
    assert_eq!(kept.core().hit.hits, fresh.core().hit.hits, "{label}: hits differ");
    assert_eq!(kept.core().paint.drawn, fresh.core().paint.drawn, "{label}: drawn rects differ");
    assert_eq!(kept.core().paint.drawn_scale, fresh.core().paint.drawn_scale, "{label}: drawn_scale differs");
    assert_eq!(kept.core().paint.seen, fresh.core().paint.seen, "{label}: seen differs");
}

#[test]
fn settled_scaled_layer_records_and_copies_unchanged_children_matching_fresh() {
    struct State {
        tick: u32,
        scale: f32,
    }

    fn bar(key: &str) -> El {
        let tabs = ["Home", "Search", "Add", "Inbox", "Me"];
        row()
            .key(key)
            .size(361.0, 64.0)
            .radius(32.0)
            .fill(oklch(0.97, 0.005, 90.0))
            .children(tabs.iter().enumerate().map(|(i, name)| {
                col()
                    .key(format!("{key}-{i}"))
                    .size(72.0, 64.0)
                    .gap(4.0)
                    .on_press(|_: &mut State| {})
                    .child(
                        el().key(format!("{key}-dot-{i}"))
                            .size(24.0, 24.0)
                            .radius(7.0)
                            .fill(oklch(0.55, 0.12, 40.0 + 60.0 * i as f32)),
                    )
                    .child(text(*name).key(format!("{key}-lbl-{i}")).color(oklch(0.3, 0.01, 90.0)))
            }))
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .w_full()
            .h_full()
            .fill(oklch(0.93, 0.01, 90.0))
            .child(
                el().key("ticker")
                    .size(40.0, 8.0)
                    .absolute(16.0, 80.0)
                    .fill(oklch(0.6, 0.12, (s.tick * 7 % 360) as f32)),
            )
            .child(el().key("unscaled-wrap").absolute(16.0, 680.0).child(bar("unscaled")))
            .child(
                el().key("scaled-wrap")
                    .absolute(16.0, 760.0)
                    .child(bar("scaled").origin(0.5, 1.0).scale(s.scale)),
            )
    }

    let dt = 1.0 / 60.0;
    for target in [0.84_f32, 0.9995, 1.2] {
        for copies_mode in [false, true] {
            let make = || {
                let mut rt = Runtime::new(State { tick: 0, scale: 1.0 }, view, (393.0, 852.0), Env::new(false, 3.0));
                rt.set_paint_keep_strict(true);
                rt
            };
            let mut rt = make();
            let mut fresh = make();
            rt.set_paint_keep_copies(copies_mode);

            rt.frame(0.0);
            fresh.frame(0.0);

            let mut saw_unkept_while_moving = false;
            let mut saw_settled_copy = false;
            for f in 1..=140 {
                let set_target = f == 3;
                rt.update(move |s, _| {
                    s.tick += 1;
                    if set_target {
                        s.scale = target;
                    }
                });
                fresh.update(move |s, _| {
                    s.tick += 1;
                    if set_target {
                        s.scale = target;
                    }
                });
                fresh.core_mut().paint.keep.off_once = true;
                rt.frame(dt);
                fresh.frame(dt);

                assert_eq!(rt.paint_keep_mismatches(), 0, "target={target} copies={copies_mode} f={f}: strict keep mismatch");
                let tab0 = idx_of(&rt, "scaled-0");
                let scaled_bar = idx_of(&rt, "scaled");
                let bar_layer = rt.core().paint.inh_cold_of(&rt.core().paint.inh_scratch[scaled_bar]).snap_layer;
                let bar_motion = rt.core().paint.inh_scratch[scaled_bar].scale_motion;
                if f >= 3 && bar_layer != 0 && (!rt.core().paint.pixel_snap.layer_settled(bar_layer) || bar_motion != ScaleMotion::Still) {
                    assert!(
                        !rt.core().paint.keep.recs[tab0].keep,
                        "target={target} f={f}: scaled layer child must not be recorded while scaling/easing",
                    );
                    saw_unkept_while_moving = true;
                }
                if f == 135 {
                    assert!(rt.core().paint.pixel_snap.layer_settled(bar_layer), "target={target}: scaled layer should be settled");
                    assert!(bar_motion == ScaleMotion::Still, "target={target}: scaled bar should be Still");
                    assert!(rt.core().paint.keep.recs[tab0].keep, "target={target}: settled scaled child must be kept");
                    // Unscaled bar (16 nodes + wrap) + 15 nodes inside settled scaled bar = 32 copied.
                    assert!(
                        rt.paint_keep_last_kept() >= 30,
                        "target={target} copies={copies_mode}: expected settled scaled children copied, got {}",
                        rt.paint_keep_last_kept(),
                    );
                    saw_settled_copy = true;
                }
                if f <= 15 || f == 60 || f >= 130 {
                    assert_parity(&rt, &fresh, &format!("target={target} copies={copies_mode} f={f}"));
                }
            }
            assert!(saw_unkept_while_moving, "target={target}: should have observed moving/easing scaled frames");
            assert!(saw_settled_copy, "target={target}: should have observed settled scaled copies");

            // Returning to 1.0 transitions cleanly back to `snap_layer == 0` with zero mismatches.
            for f in 0..90 {
                let back = f == 0;
                rt.update(move |s, _| {
                    s.tick += 1;
                    if back {
                        s.scale = 1.0;
                    }
                });
                fresh.update(move |s, _| {
                    s.tick += 1;
                    if back {
                        s.scale = 1.0;
                    }
                });
                fresh.core_mut().paint.keep.off_once = true;
                rt.frame(dt);
                fresh.frame(dt);
                assert_eq!(rt.paint_keep_mismatches(), 0);
            }
            assert_parity(&rt, &fresh, &format!("target={target} copies={copies_mode} back-to-1"));
        }
    }
}

#[test]
fn scaled_layer_invalidates_on_scale_origin_and_live_scale_changes() {
    struct State {
        tick: u32,
        scale: f32,
        origin: [f32; 2],
        live: Live<f32>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .w_full()
            .h_full()
            .child(el().key("ticker").size(20.0, 8.0).fill(oklch(0.6, 0.1, (s.tick * 13 % 360) as f32)))
            .child(
                col()
                    .key("static-scaled")
                    .size(160.0, 60.0)
                    .origin(s.origin[0], s.origin[1])
                    .scale(s.scale)
                    .scale_motion(rune_motion::Curve::Instant)
                    .fill(oklch(0.95, 0.01, 90.0))
                    .child(el().key("static-child").size(40.0, 20.0).fill(Color::WHITE))
                    .child(text("Static").key("static-lbl").color(Color::BLACK)),
            )
            .child(
                col()
                    .key("live-scaled")
                    .size(160.0, 60.0)
                    .live_scale(&s.live)
                    .fill(oklch(0.92, 0.01, 200.0))
                    .child(el().key("live-child").size(40.0, 20.0).fill(Color::WHITE))
                    .child(text("Live").key("live-lbl").color(Color::BLACK)),
            )
    }

    let dt = 1.0 / 60.0;
    let make = || {
        let mut rt = Runtime::new(
            State { tick: 0, scale: 0.84, origin: [0.5, 1.0], live: Live::new(0.8) },
            view,
            (320.0, 240.0),
            Env::new(false, 2.0),
        );
        rt.set_paint_keep_strict(true);
        rt.set_paint_keep_copies(true);
        rt
    };
    let mut rt = make();
    let mut fresh = make();
    rt.frame(0.0);
    fresh.frame(0.0);

    // Step 1: already settled at frame 0 -> copied on next ticker repaint.
    for f in 0..3 {
        rt.update(|s, _| s.tick += 1);
        fresh.update(|s, _| s.tick += 1);
        fresh.core_mut().paint.keep.off_once = true;
        rt.frame(dt);
        fresh.frame(dt);
        assert_parity(&rt, &fresh, &format!("initial settled f={f}"));
    }
    assert!(rt.core().paint.keep.recs[idx_of(&rt, "static-child")].keep);
    assert!(rt.core().paint.keep.recs[idx_of(&rt, "live-child")].keep);
    assert!(rt.paint_keep_last_kept() >= 4, "expected both settled scaled subtrees copied");

    // Step 2: instant scale change invalidates `static-child` immediately (no stale copy).
    rt.update(|s, _| {
        s.tick += 1;
        s.scale = 0.72;
    });
    fresh.update(|s, _| {
        s.tick += 1;
        s.scale = 0.72;
    });
    fresh.core_mut().paint.keep.off_once = true;
    rt.frame(dt);
    fresh.frame(dt);
    assert!(!rt.core().paint.keep.recs[idx_of(&rt, "static-child")].keep, "moving scaled layer must not keep");
    assert_parity(&rt, &fresh, "after scale change");

    // Settle past SETTLE (0.1s) so `static-child` resumes copying.
    for f in 0..14 {
        rt.update(|s, _| s.tick += 1);
        fresh.update(|s, _| s.tick += 1);
        fresh.core_mut().paint.keep.off_once = true;
        rt.frame(dt);
        fresh.frame(dt);
        assert_parity(&rt, &fresh, &format!("re-settle scale f={f}"));
    }
    assert!(rt.core().paint.keep.recs[idx_of(&rt, "static-child")].keep);

    // Step 3: origin change alone invalidates cleanly.
    rt.update(|s, _| {
        s.tick += 1;
        s.origin = [0.0, 0.0];
    });
    fresh.update(|s, _| {
        s.tick += 1;
        s.origin = [0.0, 0.0];
    });
    fresh.core_mut().paint.keep.off_once = true;
    rt.frame(dt);
    fresh.frame(dt);
    assert!(!rt.core().paint.keep.recs[idx_of(&rt, "static-child")].keep, "origin move must invalidate keep");
    assert_parity(&rt, &fresh, "after origin change");

    // Step 4: active `live_scale` gesture enters `ScaleMotion::Live` -> must NOT keep while moving/settling.
    for step in 1..=6 {
        let next = 0.8 - 0.04 * step as f32;
        rt.state.live.set(next);
        fresh.state.live.set(next);
        rt.update(|s, _| s.tick += 1);
        fresh.update(|s, _| s.tick += 1);
        fresh.core_mut().paint.keep.off_once = true;
        rt.frame(dt);
        fresh.frame(dt);
        assert!(!rt.core().paint.keep.recs[idx_of(&rt, "live-child")].keep, "live_scale moving step {step} must not keep");
        assert_parity(&rt, &fresh, &format!("live_scale step {step}"));
    }
    // Hold steady past SETTLE / STATIC_SCALE_SETTLE: `live-child` settles and resumes copying.
    for f in 0..16 {
        rt.update(|s, _| s.tick += 1);
        fresh.update(|s, _| s.tick += 1);
        fresh.core_mut().paint.keep.off_once = true;
        rt.frame(dt);
        fresh.frame(dt);
        assert_parity(&rt, &fresh, &format!("live_scale settle f={f}"));
    }
    assert!(rt.core().paint.keep.recs[idx_of(&rt, "live-child")].keep);
    assert!(rt.paint_keep_last_kept() >= 4);
}

#[test]
fn nested_scaled_layers_sibling_layers_scroll_and_rotate_exclusion() {
    struct State {
        tick: u32,
        sibling_scale: f32,
        outer_scale: f32,
        inner_scale: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rows = (0..6).map(|i| {
            row()
                .key(format!("srow-{i}"))
                .size(160.0, 24.0)
                .child(el().key(format!("sbox-{i}")).size(16.0, 16.0).fill(Color::WHITE))
                .child(text(format!("Row {i}")).key(format!("slbl-{i}")).color(Color::BLACK))
        });
        col()
            .w_full()
            .h_full()
            .child(el().key("ticker").size(20.0, 8.0).fill(oklch(0.6, 0.1, (s.tick * 11 % 360) as f32)))
            // Sibling scaled layer earlier in tree order.
            .child(
                el().key("sibling-scaled")
                    .size(80.0, 32.0)
                    .scale(s.sibling_scale)
                    .child(el().key("sibling-child").size(24.0, 16.0).fill(Color::WHITE)),
            )
            // Nested scaled layers + rotated child + scroll inside settled scaled layer.
            .child(
                col()
                    .key("outer-scaled")
                    .size(220.0, 220.0)
                    .scale(s.outer_scale)
                    .scale_motion(rune_motion::Curve::Instant)
                    .child(
                        col()
                            .key("inner-scaled")
                            .size(160.0, 48.0)
                            .scale(s.inner_scale)
                            .scale_motion(rune_motion::Curve::Instant)
                            .child(el().key("nested-child").size(30.0, 20.0).fill(Color::WHITE))
                            .child(text("Nested").key("nested-lbl").color(Color::BLACK)),
                    )
                    .child(
                        el().key("turned-in-scaled")
                            .size(40.0, 24.0)
                            .rotate(0.4)
                            .fill(Color::WHITE)
                            .child(el().key("turned-child").size(12.0, 12.0).fill(Color::BLACK)),
                    )
                    .child(
                        col()
                            .key("scaled-scroll")
                            .size(180.0, 80.0)
                            .scroll(ScrollSpec { stick_bottom: false })
                            .children(rows),
                    ),
            )
            // Unit scale (`El::scale(1.0)`) stays on `snap_layer == 0` and keeps normally.
            .child(
                el().key("unit-scale")
                    .size(60.0, 24.0)
                    .scale(1.0)
                    .child(el().key("unit-child").size(20.0, 12.0).fill(Color::WHITE)),
            )
    }

    let dt = 1.0 / 60.0;
    let make = || {
        let mut rt = Runtime::new(
            State { tick: 0, sibling_scale: 0.9, outer_scale: 0.8, inner_scale: 0.75 },
            view,
            (360.0, 360.0),
            Env::new(false, 2.0),
        );
        rt.set_paint_keep_strict(true);
        rt.set_paint_keep_copies(true);
        rt
    };
    let mut rt = make();
    let mut fresh = make();
    rt.frame(0.0);
    fresh.frame(0.0);

    // Frame 1-2: everything settled -> nested children, scroll rows, and unit-scale child keep;
    // rotated node & its child remain excluded.
    for f in 0..2 {
        rt.update(|s, _| s.tick += 1);
        fresh.update(|s, _| s.tick += 1);
        fresh.core_mut().paint.keep.off_once = true;
        rt.frame(dt);
        fresh.frame(dt);
        assert_parity(&rt, &fresh, &format!("settled all f={f}"));
    }
    assert!(rt.core().paint.keep.recs[idx_of(&rt, "nested-child")].keep);
    assert!(rt.core().paint.keep.recs[idx_of(&rt, "nested-lbl")].keep);
    assert!(rt.core().paint.keep.recs[idx_of(&rt, "srow-0")].keep);
    assert!(rt.core().paint.keep.recs[idx_of(&rt, "unit-scale")].keep);
    assert!(rt.core().paint.keep.recs[idx_of(&rt, "unit-child")].keep);
    assert!(!rt.core().paint.keep.recs[idx_of(&rt, "turned-in-scaled")].keep, "El::rotate must stay excluded");
    assert!(!rt.core().paint.keep.recs[idx_of(&rt, "turned-child")].keep, "child of El::rotate must stay excluded");
    let settled_kept = rt.paint_keep_last_kept();
    assert!(settled_kept >= 22, "expected nested + scroll + unit-scale nodes copied, got {settled_kept}");

    // Animating earlier sibling scaled layer does NOT block settled downstream scaled layers.
    rt.update(|s, _| {
        s.tick += 1;
        s.sibling_scale = 0.65;
    });
    fresh.update(|s, _| {
        s.tick += 1;
        s.sibling_scale = 0.65;
    });
    fresh.core_mut().paint.keep.off_once = true;
    rt.frame(dt);
    fresh.frame(dt);
    assert!(!rt.core().paint.keep.recs[idx_of(&rt, "sibling-child")].keep);
    assert!(rt.core().paint.keep.recs[idx_of(&rt, "nested-child")].keep);
    assert!(rt.core().paint.keep.recs[idx_of(&rt, "srow-0")].keep);
    assert!(rt.paint_keep_last_kept() >= 20, "settled scaled layers must still copy while sibling layer animates");
    assert_parity(&rt, &fresh, "sibling animating");

    // Scrolling inside a settled scaled layer repaints rows cleanly (no stale copy or bad shift),
    // then resumes copying once scroll stops.
    rt.update(|s, tx| {
        s.tick += 1;
        tx.scroll_to_y("scaled-scroll", 20.0);
    });
    fresh.update(|s, tx| {
        s.tick += 1;
        tx.scroll_to_y("scaled-scroll", 20.0);
    });
    fresh.core_mut().paint.keep.off_once = true;
    rt.frame(dt);
    fresh.frame(dt);
    assert_parity(&rt, &fresh, "scroll inside scaled layer");

    rt.update(|s, _| s.tick += 1);
    fresh.update(|s, _| s.tick += 1);
    fresh.core_mut().paint.keep.off_once = true;
    rt.frame(dt);
    fresh.frame(dt);
    assert!(rt.core().paint.keep.recs[idx_of(&rt, "srow-0")].keep);
    assert_parity(&rt, &fresh, "scroll inside scaled layer settled");

    // Changing outer scaled layer invalidates nested inner layer's children cleanly.
    rt.update(|s, _| {
        s.tick += 1;
        s.outer_scale = 0.9;
    });
    fresh.update(|s, _| {
        s.tick += 1;
        s.outer_scale = 0.9;
    });
    fresh.core_mut().paint.keep.off_once = true;
    rt.frame(dt);
    fresh.frame(dt);
    assert!(!rt.core().paint.keep.recs[idx_of(&rt, "nested-child")].keep, "outer scale change must invalidate nested children");
    assert_parity(&rt, &fresh, "outer scale changed");
}