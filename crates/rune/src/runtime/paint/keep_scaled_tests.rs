#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;
use crate::{Color, Cx, El, Env, GROWTH, GrowthSpec, Live, Runtime, ScrollSpec, StreamEdge, col, edge, el, oklch, row, text};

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
                fresh.core_mut().paint.keep.or_insert().off_once = true;
                rt.frame(dt);
                fresh.frame(dt);

                assert_eq!(rt.paint_keep_mismatches(), 0, "target={target} copies={copies_mode} f={f}: strict keep mismatch");
                let tab0 = idx_of(&rt, "scaled-0");
                let scaled_bar = idx_of(&rt, "scaled");
                let bar_layer = rt.core().paint.inh_cold_of(&rt.core().paint.inh_scratch[scaled_bar]).snap_layer;
                let bar_motion = rt.core().paint.inh_scratch[scaled_bar].scale_motion;
                if f >= 3 && bar_layer != 0 && (!rt.core().paint.pixel_snap.or_init().layer_settled(bar_layer) || bar_motion != ScaleMotion::Still) {
                    assert!(
                        !rt.core().paint.keep.or_init().recs[tab0].keep(),
                        "target={target} f={f}: scaled layer child must not be recorded while scaling/easing",
                    );
                    saw_unkept_while_moving = true;
                }
                if f == 135 {
                    assert!(rt.core().paint.pixel_snap.or_init().layer_settled(bar_layer), "target={target}: scaled layer should be settled");
                    assert!(bar_motion == ScaleMotion::Still, "target={target}: scaled bar should be Still");
                    assert!(rt.core().paint.keep.or_init().recs[tab0].keep(), "target={target}: settled scaled child must be kept");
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
                fresh.core_mut().paint.keep.or_insert().off_once = true;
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
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        rt.frame(dt);
        fresh.frame(dt);
        assert_parity(&rt, &fresh, &format!("initial settled f={f}"));
    }
    assert!(rt.core().paint.keep.or_init().recs[idx_of(&rt, "static-child")].keep());
    assert!(rt.core().paint.keep.or_init().recs[idx_of(&rt, "live-child")].keep());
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
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    rt.frame(dt);
    fresh.frame(dt);
    assert!(!rt.core().paint.keep.or_init().recs[idx_of(&rt, "static-child")].keep(), "moving scaled layer must not keep");
    assert_parity(&rt, &fresh, "after scale change");

    // Settle past SETTLE (0.1s) so `static-child` resumes copying.
    for f in 0..14 {
        rt.update(|s, _| s.tick += 1);
        fresh.update(|s, _| s.tick += 1);
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        rt.frame(dt);
        fresh.frame(dt);
        assert_parity(&rt, &fresh, &format!("re-settle scale f={f}"));
    }
    assert!(rt.core().paint.keep.or_init().recs[idx_of(&rt, "static-child")].keep());

    // Step 3: origin change alone invalidates cleanly.
    rt.update(|s, _| {
        s.tick += 1;
        s.origin = [0.0, 0.0];
    });
    fresh.update(|s, _| {
        s.tick += 1;
        s.origin = [0.0, 0.0];
    });
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    rt.frame(dt);
    fresh.frame(dt);
    assert!(!rt.core().paint.keep.or_init().recs[idx_of(&rt, "static-child")].keep(), "origin move must invalidate keep");
    assert_parity(&rt, &fresh, "after origin change");

    // Step 4: active `live_scale` gesture enters `ScaleMotion::Live` -> must NOT keep while moving/settling.
    for step in 1..=6 {
        let next = 0.8 - 0.04 * step as f32;
        rt.state.live.set(next);
        fresh.state.live.set(next);
        rt.update(|s, _| s.tick += 1);
        fresh.update(|s, _| s.tick += 1);
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        rt.frame(dt);
        fresh.frame(dt);
        assert!(!rt.core().paint.keep.or_init().recs[idx_of(&rt, "live-child")].keep(), "live_scale moving step {step} must not keep");
        assert_parity(&rt, &fresh, &format!("live_scale step {step}"));
    }
    // Hold steady past SETTLE / STATIC_SCALE_SETTLE: `live-child` settles and resumes copying.
    for f in 0..16 {
        rt.update(|s, _| s.tick += 1);
        fresh.update(|s, _| s.tick += 1);
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        rt.frame(dt);
        fresh.frame(dt);
        assert_parity(&rt, &fresh, &format!("live_scale settle f={f}"));
    }
    assert!(rt.core().paint.keep.or_init().recs[idx_of(&rt, "live-child")].keep());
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
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        rt.frame(dt);
        fresh.frame(dt);
        assert_parity(&rt, &fresh, &format!("settled all f={f}"));
    }
    assert!(rt.core().paint.keep.or_init().recs[idx_of(&rt, "nested-child")].keep());
    assert!(rt.core().paint.keep.or_init().recs[idx_of(&rt, "nested-lbl")].keep());
    assert!(rt.core().paint.keep.or_init().recs[idx_of(&rt, "srow-0")].keep());
    assert!(rt.core().paint.keep.or_init().recs[idx_of(&rt, "unit-scale")].keep());
    assert!(rt.core().paint.keep.or_init().recs[idx_of(&rt, "unit-child")].keep());
    assert!(!rt.core().paint.keep.or_init().recs[idx_of(&rt, "turned-in-scaled")].keep(), "El::rotate must stay excluded");
    assert!(!rt.core().paint.keep.or_init().recs[idx_of(&rt, "turned-child")].keep(), "child of El::rotate must stay excluded");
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
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    rt.frame(dt);
    fresh.frame(dt);
    assert!(!rt.core().paint.keep.or_init().recs[idx_of(&rt, "sibling-child")].keep());
    assert!(rt.core().paint.keep.or_init().recs[idx_of(&rt, "nested-child")].keep());
    assert!(rt.core().paint.keep.or_init().recs[idx_of(&rt, "srow-0")].keep());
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
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    rt.frame(dt);
    fresh.frame(dt);
    assert_parity(&rt, &fresh, "scroll inside scaled layer");

    rt.update(|s, _| s.tick += 1);
    fresh.update(|s, _| s.tick += 1);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    rt.frame(dt);
    fresh.frame(dt);
    assert!(rt.core().paint.keep.or_init().recs[idx_of(&rt, "srow-0")].keep());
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
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    rt.frame(dt);
    fresh.frame(dt);
    assert!(!rt.core().paint.keep.or_init().recs[idx_of(&rt, "nested-child")].keep(), "outer scale change must invalidate nested children");
    assert_parity(&rt, &fresh, "outer scale changed");
}

#[test]
fn settled_scaled_growth_card_updates_border_as_growth_bottom_moves() {
    // Unit check: `inh_keys` must distinguish `None` vs distinct finite `growth_bottom` values
    // (both `full` and `inh_base`) so a moving growth clamp never reuses stale border paint.
    let inh = Inh::default();
    let no_clips = (crate::render::NO_CLIP, crate::render::NO_CLIP);
    let k_none = inh_keys(&inh, &inh::InhMod::DEFAULT, &InhCold::DEFAULT, true, no_clips);
    let mut a = InhCold::DEFAULT;
    a.growth_bottom = Some(128.0);
    let mut b = InhCold::DEFAULT;
    b.growth_bottom = Some(160.0);
    let ka = inh_keys(&inh, &inh::InhMod::DEFAULT, &a, false, no_clips);
    let kb = inh_keys(&inh, &inh::InhMod::DEFAULT, &b, false, no_clips);
    assert_ne!(k_none.0, ka.0);
    assert_ne!(k_none.1, ka.1);
    assert_ne!(ka.0, kb.0);
    assert_ne!(ka.1, kb.1);

    struct State {
        tick: u32,
        tail_h: f32,
        streaming: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let spec = GrowthSpec {
            spring: GROWTH,
            edge: StreamEdge { mask_max: 0.0, ..edge::FEATHER },
        };
        col()
            .w_full()
            .h_full()
            .child(el().key("ticker").size(20.0, 8.0).fill(oklch(0.6, 0.1, (s.tick * 13 % 360) as f32)))
            .child(
                col()
                    .key("scaled-growth-wrap")
                    .absolute(16.0, 20.0)
                    .size(220.0, 160.0)
                    .origin(0.0, 0.0)
                    .scale(0.8)
                    .scale_motion(rune_motion::Curve::Instant)
                    .child(el().key("steady-sibling").size(40.0, 12.0).fill(Color::WHITE))
                    .child(
                        col()
                            .key("clip-box")
                            .size(200.0, 90.0)
                            .clip_soft(0.0)
                            .child(
                                col()
                                    .key("growth-stack")
                                    .w_full()
                                    .growth(spec)
                                    .child(
                                        col()
                                            .key("grow-row")
                                            .w_full()
                                            .streaming(s.streaming)
                                            .child(
                                                el().key("growth-card")
                                                    .w_full()
                                                    .h(100.0)
                                                    .radius(8.0)
                                                    .border(1.0, Color::WHITE)
                                                    .fill(oklch(0.3, 0.02, 240.0))
                                                    .growth_card(50.0, 20.0),
                                            )
                                            .child(el().key("grow-tail").w_full().h(s.tail_h)),
                                    ),
                            ),
                    ),
            )
    }

    let dt = 1.0 / 60.0;
    let make = || {
        let mut rt = Runtime::new(
            State { tick: 0, tail_h: 0.0, streaming: true },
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

    for f in 0..2 {
        rt.update(|s, _| s.tick += 1);
        fresh.update(|s, _| s.tick += 1);
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        rt.frame(dt);
        fresh.frame(dt);
        assert_parity(&rt, &fresh, &format!("growth-card initial settled f={f}"));
    }
    let card_idx = idx_of(&rt, "growth-card");
    let full_h = rt.core().paint.drawn[card_idx][3];
    assert!(rt.core().paint.keep.or_init().recs[card_idx].keep());

    // Grow the streaming row below `clip-box`'s bottom so `clip` and `fade` stay constant
    // while `growth_bottom` moves upward across frames and updates the clamped card border.
    let mut min_clamped_h = f32::INFINITY;
    let mut max_clamped_h = 0.0_f32;
    let mut clamped_steps = 0_u32;
    for f in 0..70 {
        let start_grow = f == 0;
        rt.update(move |s, _| {
            s.tick += 1;
            if start_grow {
                s.tail_h = 60.0;
            }
        });
        fresh.update(move |s, _| {
            s.tick += 1;
            if start_grow {
                s.tail_h = 60.0;
            }
        });
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        rt.frame(dt);
        fresh.frame(dt);
        assert_eq!(rt.paint_keep_mismatches(), 0, "growth-card climbing f={f}: strict keep mismatch");
        assert_parity(&rt, &fresh, &format!("growth-card climbing f={f}"));

        let row_idx = idx_of(&rt, "grow-row");
        let card_idx = idx_of(&rt, "growth-card");
        let gb = rt.core().paint.inh_cold_of(&rt.core().paint.inh_scratch[row_idx]).growth_bottom;
        let h = rt.core().paint.drawn[card_idx][3];
        if gb.is_some() && h < full_h - 1.0 {
            min_clamped_h = min_clamped_h.min(h);
            max_clamped_h = max_clamped_h.max(h);
            clamped_steps += 1;
        }
        assert!(rt.core().paint.keep.or_init().recs[idx_of(&rt, "steady-sibling")].keep());
    }
    assert!(
        clamped_steps >= 4 && max_clamped_h - min_clamped_h > 10.0,
        "expected growth_card border to clamp and climb with growth_bottom (steps={clamped_steps}, range={min_clamped_h}..{max_clamped_h}, full={full_h})",
    );

    // Finish streaming and settle: `growth_bottom` clears and the card returns to full height.
    for f in 0..40 {
        let stop = f == 0;
        rt.update(move |s, _| {
            s.tick += 1;
            if stop {
                s.streaming = false;
            }
        });
        fresh.update(move |s, _| {
            s.tick += 1;
            if stop {
                s.streaming = false;
            }
        });
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        rt.frame(dt);
        fresh.frame(dt);
        assert_eq!(rt.paint_keep_mismatches(), 0);
        assert_parity(&rt, &fresh, &format!("growth-card settle f={f}"));
    }
    let card_idx = idx_of(&rt, "growth-card");
    assert!((rt.core().paint.drawn[card_idx][3] - full_h).abs() < 0.5);
    assert!(rt.core().paint.keep.or_init().recs[card_idx].keep());
}

#[test]
fn settled_scaled_motion_snaps_press_offset_glide_never_keeps_stale_glide() {
    struct State {
        tick: u32,
        presses: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .w_full()
            .h_full()
            .child(el().key("ticker").size(20.0, 8.0).fill(oklch(0.6, 0.1, (s.tick * 17 % 360) as f32)))
            .child(
                col()
                    .key("scaled-press-wrap")
                    .absolute(16.0, 20.0)
                    .size(220.0, 140.0)
                    .origin(0.0, 0.0)
                    .scale(0.84)
                    .scale_motion(rune_motion::Curve::Instant)
                    .gap(8.0)
                    .child(
                        col()
                            .key("press-btn")
                            .size(120.0, 44.0)
                            .motion_snaps()
                            .press_offset(1.5, 6.0)
                            .press_motion(rune_motion::Curve::linear(0.2), rune_motion::Curve::linear(0.2))
                            .fill(oklch(0.95, 0.01, 90.0))
                            .on_press(|s: &mut State| s.presses += 1)
                            .child(el().key("press-child").size(48.0, 16.0).fill(Color::WHITE))
                            .child(text("Tap").key("press-lbl").color(Color::BLACK)),
                    )
                    .child(el().key("steady-peer").size(40.0, 16.0).fill(Color::WHITE)),
            )
    }

    let dt = 1.0 / 60.0;
    let make = || {
        let mut rt = Runtime::new(State { tick: 0, presses: 0 }, view, (320.0, 240.0), Env::new(false, 2.0));
        rt.set_paint_keep_strict(true);
        rt.set_paint_keep_copies(true);
        rt
    };
    let mut rt = make();
    let mut fresh = make();
    rt.frame(0.0);
    fresh.frame(0.0);

    for f in 0..2 {
        rt.update(|s, _| s.tick += 1);
        fresh.update(|s, _| s.tick += 1);
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        rt.frame(dt);
        fresh.frame(dt);
        assert_parity(&rt, &fresh, &format!("press-offset initial settled f={f}"));
    }
    let btn_idx = idx_of(&rt, "press-btn");
    let child_idx = idx_of(&rt, "press-child");
    let peer_idx = idx_of(&rt, "steady-peer");
    assert!(rt.core().paint.keep.or_init().recs[btn_idx].keep());
    assert!(rt.core().paint.keep.or_init().recs[child_idx].keep());
    assert!(rt.core().paint.keep.or_init().recs[peer_idx].keep());

    let btn_rect = rt.core().paint.drawn[btn_idx];
    let (px, py) = (btn_rect[0] + btn_rect[2] * 0.5, btn_rect[1] + btn_rect[3] * 0.5);

    // Press down: `.motion_snaps()` clears `pos_gliding`, yet `press_offset` still builds
    // offset motion and glides inside the settled scaled layer. Include `dt == 0.0` mid-glide
    // ticker frames so a stale keep-copy would otherwise skip `pixel_snap.snapped` and diverge.
    rt.pointer_move(px, py);
    rt.pointer_down(px, py);
    fresh.pointer_move(px, py);
    fresh.pointer_down(px, py);

    let mut saw_down_glide = false;
    for step in 0..20 {
        let step_dt = if step == 0 || step == 4 { 0.0 } else { dt };
        rt.update(|s, _| s.tick += 1);
        fresh.update(|s, _| s.tick += 1);
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        rt.frame(step_dt);
        fresh.frame(step_dt);
        assert_eq!(rt.paint_keep_mismatches(), 0, "press-down step={step}: strict keep mismatch");
        assert_parity(&rt, &fresh, &format!("press-down step={step}"));

        let btn_idx = idx_of(&rt, "press-btn");
        let child_idx = idx_of(&rt, "press-child");
        let peer_idx = idx_of(&rt, "steady-peer");
        let child_id = rt.core().tree.nodes[child_idx].id;
        if rt.core().paint.pixel_snap.or_init().node_gliding(child_id) {
            assert!(!rt.core().paint.keep.or_init().recs[btn_idx].keep(), "press-down step={step}: gliding button must not keep");
            assert!(!rt.core().paint.keep.or_init().recs[child_idx].keep(), "press-down step={step}: gliding child must not keep");
            assert!(rt.core().paint.keep.or_init().recs[peer_idx].keep(), "press-down step={step}: steady sibling must keep");
            saw_down_glide = true;
        }
    }
    assert!(saw_down_glide, "expected active press_offset glide under motion_snaps inside scaled layer");
    let btn_idx = idx_of(&rt, "press-btn");
    let child_idx = idx_of(&rt, "press-child");
    let child_id = rt.core().tree.nodes[child_idx].id;
    assert!(!rt.core().paint.pixel_snap.or_init().node_gliding(child_id));
    assert!(rt.core().paint.keep.or_init().recs[btn_idx].keep());
    assert!(rt.core().paint.keep.or_init().recs[child_idx].keep());

    // Release and verify the return glide also stays unkept while gliding and resumes keeping at rest.
    rt.pointer_up(px, py);
    fresh.pointer_up(px, py);
    let mut saw_up_glide = false;
    for step in 0..20 {
        let step_dt = if step == 0 || step == 4 { 0.0 } else { dt };
        rt.update(|s, _| s.tick += 1);
        fresh.update(|s, _| s.tick += 1);
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        rt.frame(step_dt);
        fresh.frame(step_dt);
        assert_eq!(rt.paint_keep_mismatches(), 0, "press-up step={step}: strict keep mismatch");
        assert_parity(&rt, &fresh, &format!("press-up step={step}"));

        let btn_idx = idx_of(&rt, "press-btn");
        let child_idx = idx_of(&rt, "press-child");
        let child_id = rt.core().tree.nodes[child_idx].id;
        if rt.core().paint.pixel_snap.or_init().node_gliding(child_id) {
            assert!(!rt.core().paint.keep.or_init().recs[btn_idx].keep(), "press-up step={step}: gliding button must not keep");
            assert!(!rt.core().paint.keep.or_init().recs[child_idx].keep(), "press-up step={step}: gliding child must not keep");
            saw_up_glide = true;
        }
    }
    assert!(saw_up_glide, "expected active press_offset release glide under motion_snaps inside scaled layer");
    assert_eq!(rt.state.presses, 1);
    let btn_idx = idx_of(&rt, "press-btn");
    let child_idx = idx_of(&rt, "press-child");
    assert!(!rt.core().paint.pixel_snap.or_init().node_gliding(rt.core().tree.nodes[child_idx].id));
    assert!(rt.core().paint.keep.or_init().recs[btn_idx].keep());
    assert!(rt.core().paint.keep.or_init().recs[child_idx].keep());
}
#[test]
fn growth_bottom_advancing_reuses_settled_cards_and_repaints_straddling_card_across_scales() {
    // Verify `mix_growth_bottom` XOR invariance across `None` vs distinct finite `growth_bottom`.
    let inh = Inh::default();
    let no_clips = (crate::render::NO_CLIP, crate::render::NO_CLIP);
    let (_, base_none) = inh_keys(&inh, &inh::InhMod::DEFAULT, &InhCold::DEFAULT, true, no_clips);
    let mut ca = InhCold::DEFAULT;
    ca.growth_bottom = Some(128.0);
    let mut cb = InhCold::DEFAULT;
    cb.growth_bottom = Some(160.0);
    let (_, base_a) = inh_keys(&inh, &inh::InhMod::DEFAULT, &ca, false, no_clips);
    let (_, base_b) = inh_keys(&inh, &inh::InhMod::DEFAULT, &cb, false, no_clips);
    assert_eq!(shift::contain::mix_growth_bottom(None), 0);
    assert_ne!(base_none, base_a);
    assert_ne!(base_a, base_b);
    assert_eq!(base_none, base_a ^ shift::contain::mix_growth_bottom(Some(128.0)));
    assert_eq!(base_none, base_b ^ shift::contain::mix_growth_bottom(Some(160.0)));

    struct State {
        trailing_h: f32,
        tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let spec = GrowthSpec {
            spring: GROWTH,
            edge: StreamEdge { mask_max: 0.0, floor: 0.0, ..edge::FEATHER },
        };
        col()
            .w_full()
            .h_full()
            .child(el().key("ticker").size(16.0, 8.0).fill(oklch(0.6, 0.1, (s.tick * 17 % 360) as f32)))
            .child(
                col()
                    .key("vp")
                    .size(260.0, 260.0)
                    .scroll(ScrollSpec { stick_bottom: true })
                    .child(
                        col()
                            .key("growth-stack")
                            .w_full()
                            .growth(spec)
                            .child(
                                col()
                                    .key("grow-row")
                                    .w_full()
                                    .gap(8.0)
                                    .streaming(true)
                                    .child(
                                        el().key("settled-card-0")
                                            .w_full()
                                            .h(56.0)
                                            .radius(8.0)
                                            .border(1.0, Color::WHITE)
                                            .fill(oklch(0.28, 0.02, 240.0))
                                            .growth_card(8.0, 20.0),
                                    )
                                    .child(
                                        el().key("settled-card-1")
                                            .w_full()
                                            .h(56.0)
                                            .radius(8.0)
                                            .border(1.0, Color::WHITE)
                                            .fill(oklch(0.30, 0.02, 220.0))
                                            .growth_card(8.0, 20.0),
                                    )
                                    .child(
                                        el().key("trailing-card")
                                            .w_full()
                                            .h(s.trailing_h)
                                            .radius(8.0)
                                            .border(1.0, Color::WHITE)
                                            .fill(oklch(0.32, 0.02, 200.0))
                                            .growth_card(8.0, 20.0),
                                    ),
                            ),
                    ),
            )
    }

    let dt = 1.0 / 60.0;
    for scale in [1.0_f32, 1.25, 1.5, 1.75, 2.0] {
        let make = |copies: bool| {
            let mut rt = Runtime::new(
                State { trailing_h: 40.0, tick: 0 },
                view,
                (300.0, 300.0),
                Env::new(false, scale),
            );
            rt.set_paint_keep_strict(true);
            rt.set_paint_keep_copies(copies);
            rt
        };
        let mut strict = make(false);
        let mut copy = make(true);
        let mut fresh = make(true);
        for rt in [&mut strict, &mut copy, &mut fresh] {
            rt.frame(0.0);
            rt.settle_all();
            rt.frame(dt);
        }

        // Grow the trailing card so `growth_bottom` climbs per frame beneath the two settled cards
        // while clamping the straddling trailing card.
        #[cfg(debug_assertions)]
        let mut prev_gb: Option<f32> = None;
        #[cfg(debug_assertions)]
        let mut settled_reused_steps = 0u32;
        let mut trailing_clamped_steps = 0u32;
        for f in 0..32usize {
            let grow = f == 0;
            for rt in [&mut strict, &mut copy, &mut fresh] {
                rt.update(move |s, _| {
                    s.tick += 1;
                    if grow {
                        s.trailing_h = 180.0;
                    }
                });
            }
            fresh.core_mut().paint.keep.or_insert().off_once = true;
            strict.frame(dt);
            copy.frame(dt);
            fresh.frame(dt);

            assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale} f={f}: strict mismatch");
            assert_parity(&copy, &fresh, &format!("growth_bottom scale={scale} f={f}"));

            let row_idx = idx_of(&strict, "grow-row");
            let tail_idx = idx_of(&strict, "trailing-card");
            let gb = strict.core().paint.inh_cold_of(&strict.core().paint.inh_scratch[row_idx]).growth_bottom;
            #[cfg(debug_assertions)]
            {
                let c0_idx = idx_of(&strict, "settled-card-0");
                let c1_idx = idx_of(&strict, "settled-card-1");
                let gb_moved = prev_gb.is_some()
                    && gb.is_some()
                    && gb.unwrap().to_bits() != prev_gb.unwrap().to_bits();
                if gb_moved
                    && strict.core().paint.keep.or_init().verify_shift[c0_idx].is_some()
                    && strict.core().paint.keep.or_init().verify_shift[c1_idx].is_some()
                {
                    settled_reused_steps += 1;
                }
                prev_gb = gb;
            }
            let tail_h = strict.core().paint.drawn[tail_idx][3];
            if gb.is_some() && tail_h < 178.0 {
                trailing_clamped_steps += 1;
                #[cfg(debug_assertions)]
                assert!(
                    strict.core().paint.keep.or_init().verify_shift[tail_idx].is_none(),
                    "scale={scale} f={f}: straddling trailing growth_card must repaint (h={tail_h})"
                );
            }
        }
        #[cfg(debug_assertions)]
        assert!(
            settled_reused_steps >= 4,
            "scale={scale}: settled cards above advancing growth_bottom must shift-reuse (steps={settled_reused_steps})"
        );
        assert!(
            trailing_clamped_steps >= 4,
            "scale={scale}: straddling trailing card must clamp while growing (steps={trailing_clamped_steps})"
        );
    }
}
#[test]
fn vertical_shift_under_stationary_growth_bottom_repaints_newly_clamped_card() {
    struct State { tail_h: f32 }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let gspec = GrowthSpec { spring: GROWTH, edge: StreamEdge { mask_max: 0.0, floor: 0.0, ..edge::FEATHER } };
        col().key("outer").size(260.0, 260.0).growth(gspec).child(
            col().key("grow-row").w_full().streaming(true)
                .child(
                    col().key("inner-vp").w_full().h(190.0).scroll(ScrollSpec { stick_bottom: false }).child(
                        col().key("inner-list").w_full()
                            .child(el().key("lead").w_full().h(120.0))
                            .child(
                                el().key("shift-card").w_full().h(70.0).radius(8.0)
                                    .border(1.0, Color::WHITE).fill(oklch(0.32, 0.02, 210.0)).growth_card(30.0, 20.0),
                            )
                            .child(el().key("pad").w_full().h(120.0)),
                    ),
                )
                .child(el().key("tail").w_full().h(s.tail_h)),
        )
    }

    let dt = 1.0 / 60.0;
    for scale in [1.0_f32, 1.5, 2.0] {
        let make = |copies: bool| {
            let mut rt = Runtime::new(State { tail_h: 0.0 }, view, (280.0, 260.0), Env::new(false, scale));
            rt.set_wheel_glide(false);
            rt.set_paint_keep_strict(true);
            rt.set_paint_keep_copies(copies);
            rt
        };
        let (mut strict, mut copy, mut fresh) = (make(false), make(true), make(true));
        for rt in [&mut strict, &mut copy, &mut fresh] {
            rt.frame(0.0);
            // Scroll inner-vp down so shift-card sits high (y=10..80, well above growth_bottom ~190).
            rt.wheel(120.0, 80.0, -110.0);
            rt.frame(0.0);
            // Start outer row growth so growth_bottom is active at ~190 px.
            rt.update(|s, _| s.tail_h = 60.0);
            rt.frame(dt);
        }
        let row_idx = idx_of(&strict, "grow-row");
        let card_idx = idx_of(&strict, "shift-card");
        let gb_before = strict.core().paint.inh_cold_of(&strict.core().paint.inh_scratch[row_idx]).growth_bottom;
        let h_before = strict.core().paint.drawn[card_idx][3];
        assert!(gb_before.is_some(), "scale={scale}: growth_bottom must be active");

        // Scroll inner-vp back up with dt = 0.0: growth_bottom stays bit-identical (stationary) while
        // shift-card translates downward across growth_bottom and must newly clamp and repaint.
        for rt in [&mut strict, &mut copy, &mut fresh] { rt.wheel(120.0, 80.0, 110.0); }
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        strict.frame(0.0);
        copy.frame(0.0);
        fresh.frame(0.0);

        let gb_after = strict.core().paint.inh_cold_of(&strict.core().paint.inh_scratch[row_idx]).growth_bottom;
        let h_after = strict.core().paint.drawn[card_idx][3];
        assert_eq!(gb_before.map(f32::to_bits), gb_after.map(f32::to_bits), "scale={scale}: growth_bottom must stay stationary");
        assert!(h_after < h_before - 1.0, "scale={scale}: shift-card must newly clamp ({h_before} -> {h_after})");
        #[cfg(debug_assertions)]
        assert!(strict.core().paint.keep.or_init().verify_shift[card_idx].is_none(), "scale={scale}: newly clamped card must not shift-reuse");
        assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale}: stationary gb strict mismatch");
        assert_parity(&copy, &fresh, &format!("stationary_gb scale={scale}"));
    }
}
