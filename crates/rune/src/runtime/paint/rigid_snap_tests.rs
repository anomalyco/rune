use crate::render::{KIND_GLYPH, KIND_RECT};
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
        .find(|i| i.params[1] == KIND_RECT && (i.fill[3] - fill_alpha_match).abs() < 0.02)
        .expect("pill fill rect");
    // Monochrome icons and text glyphs both emit KIND_GLYPH quads; asserting every quad's
    // relative Y against pill.rect[1] catches ±1 px jitter on both the icon and every glyph.
    let rel_ys: Vec<f32> = rt.instances.iter()
        .filter(|i| i.params[1] == KIND_GLYPH)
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
                .absolute(1.2, 1.2)
                .offset(0.0, *offset)
                .offset_motion(Spring::new(0.4, 0.0))
                .fill(Color::WHITE),
        )
    }

    // 1.2 * 2.0 = 2.4 px, 10.2 * 2.0 = 20.4 px: round(2.4 + 20.4) = 23 != round(2.4) + round(20.4) = 22.
    // Both start and settle must be continuous with zero 1 px jump.
    for scale in [1.25f32, 1.375, 2.0] {
        let mut rt = Runtime::new(0.0f32, view, (80.0, 80.0), Env::new(true, scale));
        rt.frame(0.0);
        let y_of = |rt: &Runtime<f32>| {
            rt.instances.iter().find(|i| i.params[1] == KIND_RECT && i.fill[3] > 0.0).unwrap().rect[1]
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
fn offset_node_inside_scroll_matches_fresh_paint_under_paint_keep() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(200.0, 160.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..16).map(|i| {
                let mut r = el().key(format!("row-{i}")).size(180.0, 24.0).fill(Color::BLACK);
                if i == 2 {
                    r = r.offset(0.0, 3.3).offset_motion(Anim::INSTANT).child(icon(&QUOTE_ICON, 16.0).color(Color::WHITE));
                }
                r
            }))
    }

    for scale in [1.25f32, 1.375, 1.75] {
        let mut rt = Runtime::new((), view, (200.0, 160.0), Env::new(true, scale));
        rt.frame(0.0);
        for _ in 0..15 {
            rt.wheel(100.0, 80.0, -0.37);
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(rt.paint_keep_mismatches(), 0, "scale={scale}: PaintKeep shift mismatch on offset row in scroll");
    }
}
