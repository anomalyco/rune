#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use crate::el::ScrollSpec;
use crate::{Align, Anim, Color, Cx, El, Env, Icon, Live, Runtime, Side, Spring, TextStyle, col, el, icon, row, text};

static QUOTE_ICON: Icon = Icon {
    name: "test-quote",
    view: 16.0,
    body: r#"<path d="M3 4h4v5H3zm6 0h4v5H9z" stroke="currentColor" stroke-width="1.5" fill="none"/>"#,
};

const LABEL_STYLE: TextStyle = TextStyle::new(13.0, 530.0).lh(20.0);
const SCALES: [f32; 9] = [1.0, 1.1, 1.25, 1.375, 1.5, 1.6, 1.75, 1.875, 2.0];

fn pill_metrics<S: 'static>(rt: &Runtime<S>, fill_alpha_match: f32) -> (f32, f32, Vec<f32>) {
    let pill = rt.instances.iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Rect) && (i.fill[3] - fill_alpha_match).abs() < 0.02)
        .expect("pill fill rect");
    // Monochrome icons and text glyphs both emit KIND_GLYPH quads; asserting every quad's
    // relative Y against pill.rect[1] catches ±1 px jitter on both the icon and every glyph.
    let rel_ys: Vec<f32> = rt.instances.iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Glyph))
        .map(|i| i.rect[1] - pill.rect[1])
        .collect();
    assert!(rel_ys.len() >= 6, "expected icon + 'Quote' glyph quads, got {}", rel_ys.len());
    (pill.rect[1], pill.rect[3], rel_ys)
}

fn pill_surface() -> El {
    row()
        .key("pill")
        .padding(2.0)
        .center_y()
        .fill(Color::BLACK.alpha(0.9))
        .child(
            row()
                .key("btn")
                .h(24.0)
                .px(9.0)
                .gap(6.0)
                .center_y()
                .child(icon(&QUOTE_ICON, 16.0).color(Color::WHITE))
                .child(text("Quote").font(LABEL_STYLE).color(Color::WHITE)),
        )
}

#[test]
fn anchored_overlay_moves_rigidly_across_fractional_scroll_at_all_scales() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("scroll")
            .size(300.0, 260.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..20).map(|i| {
                let mut r = el().key(format!("r{i}")).size(260.0, 28.0);
                if i == 3 {
                    r = r.child(el().key("anchor").size(120.0, 20.0));
                }
                r
            }));
        let overlay = pill_surface().anchored_fit("anchor", Side::Bottom, Align::Center, 8.0);
        el().size(320.0, 280.0).child(list).child(overlay)
    }

    for scale in SCALES {
        let mut rt = Runtime::new((), view, (320.0, 280.0), Env::new(true, scale));
        rt.frame(0.0);
        let (top0, h0, rel0) = pill_metrics(&rt, 0.9);
        let mut moved = false;
        for step in 1..=20 {
            rt.wheel(150.0, 120.0, -0.37);
            if step == 10 {
                // Force a mid-scroll commit so world.y updates while scrolling.
                rt.invalidate();
            }
            rt.frame(1.0 / 60.0);
            let (top, h, rel) = pill_metrics(&rt, 0.9);
            if (top - top0).abs() >= 1.0 {
                moved = true;
            }
            assert_eq!(h, h0, "scale={scale} step={step}: pill height drifted ({h} vs {h0})");
            assert_eq!(rel.len(), rel0.len());
            for (k, (a, b)) in rel.iter().zip(&rel0).enumerate() {
                assert!((a - b).abs() < 1e-3, "scale={scale} step={step} quad {k} drifted ({a} vs {b})");
            }
        }
        assert!(moved, "scale={scale}: anchored overlay must move with scroll");
        assert_eq!(rt.paint_keep_mismatches(), 0, "scale={scale}: PaintKeep mismatch");
    }
}

#[test]
fn instant_offset_drag_moves_rigidly_across_all_scales() {
    fn view(dy: &f32, _: &mut Cx<f32>) -> El {
        el().size(240.0, 200.0).child(
            pill_surface()
                .absolute(20.0, 24.3)
                .offset(0.0, *dy)
                .offset_motion(Anim::INSTANT),
        )
    }

    for scale in SCALES {
        let mut rt = Runtime::new(0.0f32, view, (240.0, 200.0), Env::new(true, scale));
        rt.frame(0.0);
        let (_, h0, rel0) = pill_metrics(&rt, 0.9);
        for step in 1..=20 {
            rt.state = step as f32 * 0.37;
            rt.invalidate();
            rt.frame(1.0 / 60.0);
            let (_, h, rel) = pill_metrics(&rt, 0.9);
            assert_eq!(h, h0, "scale={scale} step={step}: pill height drifted ({h} vs {h0})");
            // Logical element rect stays fractional; only painted GPU quads snap rigidly.
            let pill_el = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("pill")).unwrap();
            let want_y = 24.3 + step as f32 * 0.37;
            assert!((pill_el.rect[1] - want_y).abs() <= 1.0 / 32.0, "scale={scale} step={step}: offset element rect snapped ({:?} vs {want_y})", pill_el.rect);
            assert_eq!(rel.len(), rel0.len());
            for (k, (a, b)) in rel.iter().zip(&rel0).enumerate() {
                assert!((a - b).abs() < 1e-3, "scale={scale} step={step} quad {k} drifted ({a} vs {b})");
            }
        }
        assert_eq!(rt.paint_keep_mismatches(), 0, "scale={scale}: PaintKeep mismatch");
    }
}

#[test]
fn live_offset_moves_rigidly_across_all_scales() {
    struct S {
        offset: Live<[f32; 2]>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        el().size(240.0, 200.0).child(
            pill_surface()
                .absolute(20.0, 24.3)
                .live_offset(&s.offset),
        )
    }

    for scale in SCALES {
        let mut rt = Runtime::new(S { offset: Live::new([0.0, 0.0]) }, view, (240.0, 200.0), Env::new(true, scale));
        rt.frame(0.0);
        let (_, h0, rel0) = pill_metrics(&rt, 0.9);
        for step in 1..=20 {
            rt.state.offset.set([step as f32 * 0.29, step as f32 * 0.37]);
            rt.frame(1.0 / 60.0);
            let (_, h, rel) = pill_metrics(&rt, 0.9);
            assert_eq!(h, h0, "scale={scale} step={step}: pill height drifted ({h} vs {h0})");
            let pill_el = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("pill")).unwrap();
            let (want_x, want_y) = (20.0 + step as f32 * 0.29, 24.3 + step as f32 * 0.37);
            assert!(
                (pill_el.rect[0] - want_x).abs() <= 1.0 / 32.0 && (pill_el.rect[1] - want_y).abs() <= 1.0 / 32.0,
                "scale={scale} step={step}: live_offset element rect snapped ({:?} vs [{want_x}, {want_y}])",
                pill_el.rect,
            );
            assert_eq!(rel.len(), rel0.len());
            for (k, (a, b)) in rel.iter().zip(&rel0).enumerate() {
                assert!((a - b).abs() < 1e-3, "scale={scale} step={step} quad {k} drifted ({a} vs {b})");
            }
        }
        assert_eq!(rt.paint_keep_mismatches(), 0, "scale={scale}: PaintKeep mismatch");
    }
}

#[test]
fn spring_offset_glide_never_jumps_at_start_or_settle() {
    fn view(offset: &f32, _: &mut Cx<f32>) -> El {
        el().size(80.0, 80.0).child(
            el().size(10.0, 10.0)
                .absolute(1.6, 1.6)
                .offset(0.0, *offset)
                .offset_motion(Spring::new(0.4, 0.0))
                .fill(Color::WHITE),
        )
    }

    // Whole-pixel offset targets keep start, flight, and settle continuous across fractional scales.
    for scale in [1.25f32, 1.375, 2.0] {
        let mut rt = Runtime::new(0.0f32, view, (80.0, 80.0), Env::new(true, scale));
        rt.frame(0.0);
        let y_of = |rt: &Runtime<f32>| {
            rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.fill[3] > 0.0).unwrap().rect[1]
        };
        for target in [10.2f32, 0.0] {
            let before = y_of(&rt);
            rt.state = target;
            rt.invalidate();
            let mut ys = vec![before];
            for _ in 0..120 {
                rt.frame(1.0 / 120.0);
                ys.push(y_of(&rt));
            }
            let steps: Vec<f32> = ys.windows(2).map(|w| (w[1] - w[0]).abs()).collect();
            assert!(steps[0] < 0.3, "scale={scale} target={target}: start jumped: {:?}", &ys[..5]);
            assert!(steps[steps.len() - 20..].iter().all(|&d| d < 0.1), "scale={scale} target={target}: settle jumped: {:?}", &ys[ys.len() - 20..]);
            assert_eq!(ys.last().unwrap().fract(), 0.0, "scale={scale} target={target}: must land on whole pixel");
        }
    }
}

#[test]
fn fixed_offset_inside_scroll_keeps_constant_gap_to_siblings_and_paint_keep_parity() {
    // A static `El::offset(0, -3)` (e.g. chevron nudge) inside a
    // scrolling list must keep an invariant device-pixel gap to its un-offset sibling across
    // fractional scroll steps and preserve PaintKeep shift-copy parity.
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(200.0, 160.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..16).map(|i| {
                let mut r = el().key(format!("row-{i}")).size(180.0, 24.0);
                if i == 2 {
                    r = r
                        .child(el().key("sib").absolute(0.0, 4.0).size(20.0, 16.0).fill(Color::BLACK.alpha(0.6)))
                        .child(el().key("nudged").absolute(30.0, 4.0).size(20.0, 16.0).offset(0.0, -3.0).fill(Color::BLACK.alpha(0.8)));
                }
                r
            }))
    }

    for scale in [1.25f32, 1.375, 1.75] {
        let mut rt = Runtime::new((), view, (200.0, 160.0), Env::new(true, scale));
        rt.frame(0.0);
        let gap = |rt: &Runtime<()>| {
            let sib = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect) && (i.fill[3] - 0.6).abs() < 0.02).unwrap();
            let nudged = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect) && (i.fill[3] - 0.8).abs() < 0.02).unwrap();
            nudged.rect[1] - sib.rect[1]
        };
        let gap0 = gap(&rt);
        for step in 1..=20 {
            rt.wheel(100.0, 80.0, -0.37);
            rt.frame(1.0 / 60.0);
            assert_eq!(gap(&rt), gap0, "scale={scale} step={step}: nudged sibling gap drifted");
        }
        assert_eq!(rt.paint_keep_mismatches(), 0, "scale={scale}: PaintKeep shift mismatch");
    }
}

#[test]
fn horizontal_offset_preserves_vertical_centring_in_track() {
    // Offsetting a switch knob horizontally must not break vertical
    // centring inside its painted track at fractional scales.
    fn view(dx: &f32, _: &mut Cx<f32>) -> El {
        let knob = el().size(16.0, 16.0).absolute(2.0, 2.0).offset(*dx, 0.0).fill(Color::WHITE);
        el().size(80.0, 60.0).child(el().size(44.0, 20.0).absolute(3.0, 11.25).fill(Color::BLACK).child(knob))
    }

    for scale in [1.25f32, 1.375, 1.75] {
        let mut rt = Runtime::new(0.0f32, view, (80.0, 60.0), Env::new(true, scale));
        rt.frame(0.0);
        for dx in [0.0f32, 18.0, 18.3, 0.0] {
            rt.state = dx;
            rt.invalidate();
            for _ in 0..80 { rt.frame(1.0 / 120.0); }
            let rects: Vec<_> = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Rect) && i.fill[3] > 0.0).map(|i| i.rect).collect();
            let (track, knob) = (rects[0], rects[1]);
            let above = knob[1] - track[1];
            let below = (track[1] + track[3]) - (knob[1] + knob[3]);
            assert_eq!(above, below, "scale={scale} dx={dx}: vertical centring broke ({above} vs {below})");
        }
    }
}

#[test]
fn idle_offset_copied_by_paint_keep_over_120_frames_reverses_without_jump() {
    // A static offset subtree copied by PaintKeep for >120
    // frames in release mode (force_copy) must reverse cleanly with 0 px jump on Frame 1.
    struct S { off: f32, tick: u32 }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        el().size(120.0, 80.0)
            .child(el().key("card").size(20.0, 10.0).absolute(1.15, 1.15).offset(0.0, s.off).offset_motion(Spring::new(0.4, 0.0)).fill(Color::BLACK))
            .child(el().key("pulse").size(10.0, 10.0).absolute(80.0, 10.0).fill(if s.tick.is_multiple_of(2) { Color::WHITE } else { Color::BLACK }))
    }

    let mut rt = Runtime::new(S { off: 10.2, tick: 0 }, view, (120.0, 80.0), Env::new(true, 1.25));
    rt.paint.keep.or_insert().force_copy = true;
    rt.frame(0.0);
    for t in 1..=150 {
        rt.state.tick = t;
        rt.invalidate();
        rt.frame(1.0 / 60.0);
    }
    let y_of = |rt: &Runtime<S>| rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.rect[2] > 20.0).unwrap().rect[1];
    let before = y_of(&rt);
    rt.state.off = 0.0;
    rt.invalidate();
    rt.frame(1.0 / 120.0);
    let after1 = y_of(&rt);
    assert!((after1 - before).abs() < 0.3, "start jumped after 150 copied frames: {before} -> {after1}");
}

#[test]
fn concurrent_frame_resize_and_offset_glide_never_jumps() {
    // Starting a height change and offset glide on the same
    // frame must not jump either edge on Frame 1.
    struct S { h: f32, off: f32 }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        el().size(80.0, 80.0).child(
            el().size(10.0, s.h)
                .absolute(1.15, 1.15)
                .offset(0.0, s.off)
                .offset_motion(Spring::new(0.4, 0.0))
                .fill(Color::WHITE),
        )
    }

    let mut rt = Runtime::new(S { h: 10.0, off: 0.0 }, view, (80.0, 80.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let bot = |rt: &Runtime<S>| {
        let r = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.fill[3] > 0.0).unwrap().rect;
        r[1] + r[3]
    };
    let b0 = bot(&rt);
    rt.state = S { h: 10.2, off: 10.2 };
    rt.invalidate();
    rt.frame(1.0 / 120.0);
    let b1 = bot(&rt);
    assert!((b1 - b0).abs() < 0.4, "concurrent frame+offset jumped on frame 1: {b0} -> {b1}");
}

#[test]
fn anchored_overlay_with_animating_offset_does_not_jump_on_start() {
    // An anchored overlay starting an `El::offset` spring must not
    // jump 1 px on Frame 1.
    fn view(off: &f32, _: &mut Cx<f32>) -> El {
        el().size(200.0, 200.0)
            .child(el().key("anchor").absolute(20.0, 20.15).size(60.0, 20.0))
            .child(
                el().key("pop")
                    .size(40.0, 20.0)
                    .fill(Color::BLACK)
                    .offset(0.0, *off)
                    .offset_motion(Spring::new(0.4, 0.0))
                    .anchored("anchor", Side::Bottom, Align::Start, 4.0),
            )
    }

    let mut rt = Runtime::new(0.0f32, view, (200.0, 200.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let y_of = |rt: &Runtime<f32>| rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.fill[3] > 0.0).unwrap().rect[1];
    let y0 = y_of(&rt);
    rt.state = 10.2;
    rt.invalidate();
    rt.frame(1.0 / 120.0);
    let y1 = y_of(&rt);
    assert!((y1 - y0).abs() < 0.4, "anchored overlay offset spring jumped on frame 1: {y0} -> {y1}");
}

#[test]
fn paint_contained_self_keeps_absolute_overlay_rigid_across_all_scales() {
    fn view(pos: &(f32, f32), _: &mut Cx<(f32, f32)>) -> El {
        el().size(240.0, 200.0).child(
            pill_surface()
                .absolute(pos.0, pos.1)
                .motion(Spring::NONE)
                .paint_contained_self(),
        )
    }

    let pill_w = |rt: &Runtime<(f32, f32)>| {
        rt.instances.iter()
            .find(|i| i.kind() == Some(crate::render::Kind::Rect) && (i.fill[3] - 0.9).abs() < 0.02)
            .unwrap()
            .rect[2]
    };

    for scale in SCALES {
        let mut rt = Runtime::new((20.0f32, 24.3f32), view, (240.0, 200.0), Env::new(true, scale));
        rt.frame(0.0);
        let w0 = pill_w(&rt);
        let (_, h0, rel0) = pill_metrics(&rt, 0.9);
        for step in 1..=20 {
            rt.state = (20.0 + step as f32 * 0.29, 24.3 + step as f32 * 0.37);
            rt.invalidate();
            rt.frame(1.0 / 60.0);
            let w = pill_w(&rt);
            let (_, h, rel) = pill_metrics(&rt, 0.9);
            assert_eq!(w, w0, "scale={scale} step={step}: pill width drifted ({w} vs {w0})");
            assert_eq!(h, h0, "scale={scale} step={step}: pill height drifted ({h} vs {h0})");
            assert_eq!(rel.len(), rel0.len());
            for (k, (a, b)) in rel.iter().zip(&rel0).enumerate() {
                assert!((a - b).abs() < 1e-3, "scale={scale} step={step} quad {k} drifted ({a} vs {b})");
            }
        }
        assert_eq!(rt.paint_keep_mismatches(), 0, "scale={scale}: PaintKeep mismatch");
    }
}

#[test]
fn paint_contained_self_spring_resize_never_pops_children_at_start_or_settle() {
    fn view(w: &f32, _: &mut Cx<f32>) -> El {
        el().size(240.0, 200.0).child(
            el().key("card")
                .absolute(10.2, 24.3)
                .size(*w, 40.0)
                .motion(Spring::new(0.3, 0.0))
                .paint_contained_self()
                .fill(Color::BLACK.alpha(0.5))
                .child(el().key("inner").absolute(4.0, 2.2).size(20.0, 16.0).fill(Color::BLACK.alpha(0.9))),
        )
    }

    for scale in [1.25f32, 1.375, 1.5] {
        let mut rt = Runtime::new(100.0f32, view, (240.0, 200.0), Env::new(true, scale));
        rt.frame(0.0);
        let inner_y = |rt: &Runtime<f32>| {
            rt.instances.iter()
                .find(|i| i.kind() == Some(crate::render::Kind::Rect) && (i.fill[3] - 0.9).abs() < 0.02)
                .unwrap()
                .rect[1]
        };
        let y0 = inner_y(&rt);
        rt.state = 140.0;
        rt.invalidate();
        for f in 0..80 {
            rt.frame(1.0 / 120.0);
            let y = inner_y(&rt);
            assert!((y - y0).abs() < 1e-3, "scale={scale} frame={f}: inner child popped ({y} vs {y0})");
        }
    }
}

#[test]
fn nested_paint_contained_inside_paint_contained_self_does_not_double_count_origin() {
    // Outer SelfOrigin at y = 10.3, nested paint_contained([0.0, 20.6]), child at window y = 25.2.
    // At 1x: round(25.2 - 20.6) + round(20.6) = 5 + 21 = 26 (double-counting would yield 25).
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().size(200.0, 200.0).child(
            el().absolute(0.0, 10.3)
                .size(120.0, 120.0)
                .paint_contained_self()
                .child(
                    el().absolute(0.0, 10.3)
                        .size(100.0, 100.0)
                        .paint_contained([0.0, 20.6])
                        .child(el().absolute(0.0, 4.6).size(20.0, 10.0).fill(Color::BLACK.alpha(0.9))),
                ),
        )
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let child = rt.instances.iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Rect) && (i.fill[3] - 0.9).abs() < 0.02)
        .unwrap();
    assert_eq!(child.rect[1], 26.0, "nested paint_contained double-counted SelfOrigin: {:?}", child.rect);
}

#[test]
fn paint_contained_self_position_spring_and_retarget_never_jumps() {
    // Springing the SelfOrigin node's own origin (10.4 -> 20.7, then mid-flight retarget -> 30.2)
    // must start, retarget, and land without a 1 px pop on either the card or its inner child.
    fn view(x: &f32, _: &mut Cx<f32>) -> El {
        el().size(240.0, 120.0).child(
            el().key("card")
                .absolute(*x, 10.4)
                .size(40.0, 30.0)
                .motion(Spring::new(0.4, 0.0))
                .paint_contained_self()
                .fill(Color::BLACK.alpha(0.5))
                .child(el().key("inner").absolute(2.2, 2.2).size(16.0, 12.0).fill(Color::BLACK.alpha(0.9))),
        )
    }

    for scale in [1.0f32, 1.25, 1.375] {
        let mut rt = Runtime::new(10.4f32, view, (240.0, 120.0), Env::new(true, scale));
        rt.frame(0.0);
        let xs = |rt: &Runtime<f32>| {
            let card = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect) && (i.fill[3] - 0.5).abs() < 0.02).unwrap().rect[0];
            let inner = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect) && (i.fill[3] - 0.9).abs() < 0.02).unwrap().rect[0];
            (card, inner)
        };
        let mut prev = xs(&rt);
        let rel0 = prev.1 - prev.0;
        rt.state = 20.7;
        rt.invalidate();
        for f in 0..160 {
            if f == 20 {
                // Retarget mid-flight to a different fractional rest.
                rt.state = 30.2;
                rt.invalidate();
            }
            rt.frame(1.0 / 120.0);
            let cur = xs(&rt);
            let max_step = 0.7 * scale;
            assert!(cur.0 >= prev.0 - 1e-3 && cur.0 - prev.0 < max_step, "scale={scale} f={f}: card jumped {} -> {}", prev.0, cur.0);
            assert!(cur.1 >= prev.1 - 1e-3 && cur.1 - prev.1 < max_step, "scale={scale} f={f}: inner jumped {} -> {}", prev.1, cur.1);
            // `Scene::presented` quantizes `card` and `inner` independently on the 1/64 px grid
            // while gliding, so mid-flight spacing stays within 1/32 px and lands bit-exact at rest.
            assert!(((cur.1 - cur.0) - rel0).abs() <= 1.0 / 32.0, "scale={scale} f={f}: inner drifted from card ({} vs {rel0})", cur.1 - cur.0);
            prev = cur;
        }
        assert_eq!(prev.0.fract(), 0.0, "scale={scale}: card must land snapped");
        assert_eq!(prev.1.fract(), 0.0, "scale={scale}: inner must land snapped");
        assert_eq!(prev.1 - prev.0, rel0, "scale={scale}: inner must land at exact relative offset");
    }
}

#[test]
fn paint_contained_self_keeps_split_pane_second_child_and_inner_scroll_rigid() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn view(first_h: &f32, _: &mut Cx<f32>) -> El {
        let second = col()
            .key("split-second")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .motion(Spring::NONE)
            .paint_contained_self()
            .child(pill_surface())
            .child(
                col()
                    .key("inner-scroll")
                    .w_full()
                    .h(120.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .children((0..12).map(|i| el().key(format!("sr-{i}")).size(160.0, 22.0).fill(Color::BLACK.alpha(0.5)))),
            );
        col()
            .size(240.0, 260.0)
            .child(el().key("split-first").w_full().h(*first_h).motion(Spring::NONE))
            .child(second)
    }

    for scale in SCALES {
        let mut rt = Runtime::new(40.0f32, view, (240.0, 260.0), Env::new(true, scale));
        rt.frame(0.0);
        let (_, h0, rel0) = pill_metrics(&rt, 0.9);
        for step in 1..=15 {
            rt.state = 40.0 + step as f32 * 0.37;
            rt.invalidate();
            rt.frame(1.0 / 60.0);
            let (_, h, rel) = pill_metrics(&rt, 0.9);
            assert_eq!(h, h0, "scale={scale} step={step}: split-second pill height drifted ({h} vs {h0})");
            for (k, (a, b)) in rel.iter().zip(&rel0).enumerate() {
                assert!((a - b).abs() < 1e-3, "scale={scale} step={step} quad {k} drifted ({a} vs {b})");
            }
        }
        // Scroll the inner scroll viewport while split-second stays put: verify PaintKeep both
        // reuses inner rows (last_kept > 0) and matches fresh paint byte-for-byte.
        let mut reused = false;
        for _ in 0..8 {
            rt.wheel(100.0, 180.0, -0.37);
            rt.frame(1.0 / 60.0);
            reused |= rt.paint.keep.or_init().last_kept > 0;
        }
        assert!(reused, "scale={scale}: expected PaintKeep reuse inside split-second inner scroll");
        assert_eq!(rt.paint_keep_mismatches(), 0, "scale={scale}: PaintKeep mismatch in split-second scroll");
    }
}

#[test]
fn offset_spring_x_glide_keeps_coretext_quantized_text_within_one_phase() {
    // Regression: paint-only offset snapping shifts `r_paint_exact` before 1/64 px quantization,
    // so `pixel_snap::motion` must also derive `by` from the offset-snapped resting rect. Any
    // ±1/64 px residual in `rest_a = r_paint_exact - by` leaks into `exact_off` and causes
    // CoreGraphics' flooring `glyph_x` (1 step/px at 48 ppem, 2 steps/px at 26 ppem) to drop
    // boundary glyphs by a full step during horizontal glides.
    let ink_x = |instances: &[crate::render::Instance], atlas: &crate::text::Atlas| -> f32 {
        let size = crate::text::ATLAS_SIZE as usize;
        let (mut sum, mut sx) = (0.0f64, 0.0f64);
        for i in instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)) {
            let data = atlas.page_data(i.params[2] as usize).unwrap();
            let (u, v) = (i.uv[0] as usize, i.uv[1] as usize);
            for y in 0..i.rect[3] as usize {
                for x in 0..i.rect[2] as usize {
                    let c = data[(v + y) * size + u + x] as f64;
                    sum += c;
                    sx += c * (i.rect[0] as f64 + x as f64 + 0.5);
                }
            }
        }
        assert!(sum > 0.0);
        (sx / sum) as f32
    };

    // Case 1: 48 ppem heading (24 pt @ 2x, 1 step/px under FontSmoothing::On).
    fn heading_view(x: &f32, _: &mut Cx<f32>) -> El {
        el().size(280.0, 100.0).child(
            col()
                .absolute(20.0, 20.0)
                .padding(10.0)
                .fill(Color::WHITE.mix(Color::BLACK, 0.8))
                .offset(*x, 0.0)
                .offset_motion(Spring::new(0.35, 0.0))
                .child(text("Centered").font(TextStyle::new(24.0, 600.0)).color(Color::WHITE)),
        )
    }
    let mut rt = Runtime::new(0.0f32, heading_view, (280.0, 100.0), Env::new(true, 2.0));
    rt.set_font_smoothing(crate::FontSmoothing::On);
    rt.frame(0.0);
    let (mut lo, mut hi) = (f32::MAX, f32::MIN);
    for k in 1..=180 {
        let t = k as f32 / 60.0;
        let d = 2.5 * (0.5 - 0.5 * (std::f32::consts::TAU * t / 3.0).cos());
        rt.update(|x, _| *x = d);
        rt.frame(1.0 / 60.0);
        let card_x = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.fill[3] > 0.0).unwrap().rect[0];
        let off = ink_x(&rt.instances, &rt.text.atlas) - card_x;
        (lo, hi) = (lo.min(off), hi.max(off));
    }
    let spread = hi - lo;
    assert!(spread <= 0.30, "48 ppem CoreText x-glide spread {spread:.3} px > 0.30 px");

    // Case 2: 26 ppem body text (13 pt @ 2x, 2 steps/px under FontSmoothing::On), fast spring @ 120 Hz.
    fn body_view(x: &f32, _: &mut Cx<f32>) -> El {
        el().size(240.0, 120.0).child(
            col()
                .absolute(20.0, 30.0)
                .padding(12.0)
                .radius(10.0)
                .fill(Color::WHITE.mix(Color::BLACK, 0.8))
                .border(1.0, Color::WHITE.mix(Color::BLACK, 0.6))
                .offset(*x, 0.0)
                .offset_motion(Spring::new(0.08, 0.0))
                .child(text("Quiet harbor glides").font(TextStyle::new(13.0, 500.0)).color(Color::WHITE)),
        )
    }
    let mut rt = Runtime::new(0.0f32, body_view, (240.0, 120.0), Env::new(true, 2.0));
    rt.set_font_smoothing(crate::FontSmoothing::On);
    rt.frame(0.0);
    let (mut lo, mut hi) = (f32::MAX, f32::MIN);
    for k in 1..=600 {
        let t = k as f32 / 120.0;
        let d = -2.5 * (0.5 - 0.5 * (std::f32::consts::TAU * t / 5.0).cos());
        rt.update(|x, _| *x = d);
        rt.frame(1.0 / 120.0);
        let card_x = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.fill[3] > 0.0).unwrap().rect[0];
        let off = ink_x(&rt.instances, &rt.text.atlas) - card_x;
        (lo, hi) = (lo.min(off), hi.max(off));
    }
    let spread = hi - lo;
    assert!(spread <= 0.30, "26 ppem CoreText x-glide spread {spread:.3} px > 0.30 px");
}
