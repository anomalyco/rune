//! Headless Runtime, CPU-boot, clipping, LCD-safety, rich-span, view_box, and accessibility
//! tests for `El::text_path` (`TextPath`, `TextAnchor`).

use std::f32::consts::{FRAC_PI_4, PI};

use super::*;
use crate::color::Color;
use crate::edit::TextEdit;
use crate::el::{col, el, rich, text, text_input};
use crate::render::cpu_boot::{self, Scene, Target};
use crate::render::{KIND_GLYPH, KIND_LAYER, KIND_LAYER_END};
use crate::{FontSmoothing, Path, Span, TextAnchor, TextPath, TextStyle};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32, clear: [f32; 4]) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), clear).srgb_blend(true);
    cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
    px
}

fn glyph_instances<S: 'static>(rt: &Runtime<S>) -> Vec<&crate::render::Instance> {
    rt.instances.iter().filter(|i| i.params[1] == KIND_GLYPH).collect()
}

fn layer_count<S: 'static>(rt: &Runtime<S>) -> usize {
    rt.instances
        .iter()
        .filter(|i| i.params[1] == KIND_LAYER || i.params[1] == KIND_LAYER_END)
        .count()
}

fn glyph_center_x(i: &crate::render::Instance) -> f32 {
    i.rect[0] + i.rect[2] * 0.5
}

fn glyph_center_y(i: &crate::render::Instance) -> f32 {
    i.rect[1] + i.rect[3] * 0.5
}

#[test]
fn text_path_builder_keeps_plain_cold_empty_clears_and_disables_selectable() {
    let plain = text("plain");
    assert!(plain.text.as_ref().unwrap().cold.is_empty());
    assert!(!plain.text.as_ref().unwrap().has_text_path());

    // Selectable before or after `.text_path(..)` stays disabled.
    let tp = TextPath::arc([100.0, 100.0], 60.0, -2.0, -1.0)
        .anchor(TextAnchor::Middle)
        .start_offset_frac(0.5);
    assert_eq!(tp.text_anchor(), TextAnchor::Middle);
    assert_eq!(tp.view_box_size(), None);

    let before = text("curved").selectable(true).text_path(tp.clone());
    assert!(before.text.as_ref().unwrap().has_text_path());
    assert!(!before.text.as_ref().unwrap().selectable);

    let mut after = text("curved").text_path(tp.clone()).selectable(true);
    assert!(after.text.as_ref().unwrap().has_text_path());
    assert!(!after.text.as_ref().unwrap().selectable);

    after.set_text_path(None);
    assert!(!after.text.as_ref().unwrap().has_text_path());

    // Non-text elements and editable fields ignore text_path cleanly.
    let box_el = el().text_path(tp.clone());
    assert!(box_el.text.is_none());

    let edit = TextEdit::new("editable");
    let field = text_input(&edit, TextStyle::new(14.0, 400.0)).text_path(tp);
    assert!(!field.text.as_ref().unwrap().has_text_path());

    // Invalid view_box clears to None; non-finite offsets normalize to 0.
    let guarded = TextPath::new(Path::new().move_to([0.0, 0.0]).line_to([100.0, 0.0]))
        .view_box(0.0, 100.0)
        .view_box(f32::NAN, 50.0)
        .start_offset(f32::NAN)
        .start_offset_frac(f32::INFINITY)
        .baseline_offset(f32::NEG_INFINITY);
    assert_eq!(guarded.view_box_size(), None);
    assert_eq!(guarded.resolve_start_px(100.0, 20.0, 1.0), 0.0);
}

#[test]
fn text_anchor_start_middle_end_and_baseline_offset_align_on_horizontal_path() {
    struct S {
        anchor: TextAnchor,
        frac: f32,
        baseline: f32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let line = Path::new().move_to([0.0, 60.0]).line_to([240.0, 60.0]);
        let tp = TextPath::new(line)
            .anchor(s.anchor)
            .start_offset_frac(s.frac)
            .baseline_offset(s.baseline);
        col().child(
            text("ABCDE")
                .key("h")
                .font(TextStyle::new(20.0, 500.0))
                .size(240.0, 120.0)
                .text_path(tp),
        )
    }

    let run = |anchor: TextAnchor, frac: f32, baseline: f32| -> (Vec<f32>, Vec<f32>, Vec<f32>) {
        let mut rt = Runtime::new(
            S { anchor, frac, baseline },
            view,
            (260.0, 140.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert_eq!(layer_count(&rt), 0, "text_path must not open offscreen layers");
        let gs = glyph_instances(&rt);
        assert_eq!(gs.len(), 5, "expected 5 glyphs for ABCDE");
        (
            gs.iter().map(|g| glyph_center_x(g)).collect(),
            gs.iter().map(|g| glyph_center_y(g)).collect(),
            gs.iter().map(|g| g.params[0]).collect(),
        )
    };

    let (sx, sy, sa) = run(TextAnchor::Start, 0.0, 0.0);
    let (mx, _, _) = run(TextAnchor::Middle, 0.5, 0.0);
    let (ex, _, _) = run(TextAnchor::End, 1.0, 0.0);

    // Strictly ordered left to right and unrotated along horizontal path.
    assert!(sx.windows(2).all(|w| w[1] > w[0]), "Start x strictly increases: {sx:?}");
    assert!(sa.iter().all(|&a| a == 0.0), "horizontal path has zero angle: {sa:?}");

    let mid_of = |xs: &[f32]| (xs[0] + xs[xs.len() - 1]) * 0.5;
    assert!(mid_of(&sx) < 60.0, "Start sits near left end: {sx:?}");
    assert!((mid_of(&mx) - 120.0).abs() < 6.0, "Middle centers near 120: {mx:?}");
    assert!(mid_of(&ex) > 180.0, "End sits near right end: {ex:?}");

    // Baseline offset shifts perpendicular (+y down, -y up).
    let (_, sy_down, _) = run(TextAnchor::Start, 0.0, 12.0);
    let (_, sy_up, _) = run(TextAnchor::Start, 0.0, -12.0);
    assert!((sy_down[0] - sy[0] - 12.0).abs() < 0.25, "down={sy_down:?} base={sy:?}");
    assert!((sy[0] - sy_up[0] - 12.0).abs() < 0.25, "up={sy_up:?} base={sy:?}");
}

#[test]
fn circular_arc_rotates_glyphs_without_offscreen_layers_and_paints_on_cpu() {
    fn view_cw(_: &(), _: &mut Cx<()>) -> El {
        let tp = TextPath::arc([140.0, 140.0], 90.0, -3.0 * FRAC_PI_4, -FRAC_PI_4)
            .anchor(TextAnchor::Middle)
            .start_offset_frac(0.5);
        col().child(
            text("2026-12-10")
                .key("cw-arc")
                .font(TextStyle::new(18.0, 600.0))
                .color(Color::WHITE)
                .size(280.0, 280.0)
                .text_path(tp),
        )
    }

    let (w, h) = (280u32, 280u32);
    let mut rt = Runtime::new((), view_cw, (w as f32, h as f32), Env::new(true, 1.0));
    rt.frame(0.0);

    assert_eq!(layer_count(&rt), 0, "curved text must emit zero offscreen KIND_LAYER instances");
    let gs = glyph_instances(&rt);
    assert_eq!(gs.len(), 10, "expected 10 glyphs for 2026-12-10");
    assert!(gs.first().unwrap().params[0] < -0.1, "left end tilts up-right: {}", gs[0].params[0]);
    assert!(gs.last().unwrap().params[0] > 0.1, "right end tilts down-right: {}", gs[9].params[0]);
    assert!(
        gs.windows(2).all(|w| w[1].params[0] >= w[0].params[0]),
        "CW arc tangent angles increase monotonically left-to-right"
    );
    for g in &gs {
        assert_eq!(g.radii, [0.0; 4], "curved glyph uses grayscale atlas mask (not LCD or outline)");
        assert!(g.uv[2] > 0.0 && g.uv[3] > 0.0, "curved glyph carries explicit bilinear UV span");
    }

    // CPU painter rasterizes visible pixels on both halves of the top arc, leaving corners clear.
    let px = render_cpu(&rt, w, h, [0.0, 0.0, 0.0, 0.0]);
    let (mut left_ink, mut right_ink, mut corner_ink) = (0usize, 0usize, 0usize);
    for y in 0..h {
        for x in 0..w {
            let a = px[((y * w + x) * 4 + 3) as usize];
            if a == 0 {
                continue;
            }
            if (x < 20 && y < 20) || (x > w - 20 && y > h - 20) {
                corner_ink += 1;
            }
            if y < 120 {
                if x < 140 { left_ink += 1; } else { right_ink += 1; }
            }
        }
    }
    assert_eq!(corner_ink, 0, "corners outside curved text must stay transparent");
    assert!(left_ink > 30 && right_ink > 30, "both arc halves must draw ink: L={left_ink} R={right_ink}");

    // Bottom arc counter-clockwise: text reads left-to-right upright along the bottom.
    fn view_ccw(_: &(), _: &mut Cx<()>) -> El {
        let tp = TextPath::arc([140.0, 140.0], 90.0, 3.0 * FRAC_PI_4, FRAC_PI_4)
            .anchor(TextAnchor::Middle)
            .start_offset_frac(0.5);
        col().child(
            text("BOTTOM")
                .key("ccw-arc")
                .font(TextStyle::new(18.0, 600.0))
                .size(280.0, 280.0)
                .text_path(tp),
        )
    }
    let mut rt_ccw = Runtime::new((), view_ccw, (280.0, 280.0), Env::new(true, 1.0));
    rt_ccw.frame(0.0);
    let ccw_gs = glyph_instances(&rt_ccw);
    assert_eq!(ccw_gs.len(), 6);
    assert!(
        ccw_gs.windows(2).all(|w| glyph_center_x(w[1]) > glyph_center_x(w[0])),
        "CCW bottom arc reads left-to-right"
    );
    assert!(ccw_gs.first().unwrap().params[0] > 0.1);
    assert!(ccw_gs.last().unwrap().params[0] < -0.1);
}

#[test]
fn clipping_empty_zero_length_and_nan_paths_behave_safely() {
    struct S {
        tp: TextPath,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().child(
            text("ABCDEFGHIJ")
                .key("clip")
                .font(TextStyle::new(20.0, 500.0))
                .size(200.0, 100.0)
                .text_path(s.tp.clone()),
        )
    }

    let count_for = |tp: TextPath| -> usize {
        let mut rt = Runtime::new(S { tp }, view, (220.0, 120.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let gs = glyph_instances(&rt);
        for g in &gs {
            assert!(g.rect.iter().all(|v| v.is_finite()), "finite rect: {:?}", g.rect);
            assert!(g.params.iter().all(|v| v.is_finite()), "finite params: {:?}", g.params);
        }
        gs.len()
    };

    // Short path clips overflowing trailing glyphs.
    let short_n = count_for(TextPath::new(Path::new().move_to([0.0, 40.0]).line_to([24.0, 40.0])));
    assert!(short_n > 0 && short_n < 10, "expected partial clip on short path, got {short_n}");

    // Negative start_offset clips leading glyphs while keeping trailing ones inside the path.
    let neg_n = count_for(
        TextPath::new(Path::new().move_to([0.0, 40.0]).line_to([200.0, 40.0])).start_offset(-40.0),
    );
    assert!(neg_n > 0 && neg_n < 10, "expected leading clip on negative offset, got {neg_n}");

    // Offset past path end clips everything.
    assert_eq!(
        count_for(
            TextPath::new(Path::new().move_to([0.0, 40.0]).line_to([200.0, 40.0]))
                .start_offset_frac(2.0),
        ),
        0
    );

    // Empty, zero-length, zero-radius, zero-sweep, and NaN paths emit zero glyphs safely.
    assert_eq!(count_for(TextPath::new(Path::new())), 0);
    assert_eq!(count_for(TextPath::new(Path::new().move_to([10.0, 10.0]).line_to([10.0, 10.0]))), 0);
    assert_eq!(count_for(TextPath::arc([50.0, 50.0], 0.0, 0.0, PI)), 0);
    assert_eq!(count_for(TextPath::arc([50.0, 50.0], 50.0, 1.0, 1.0)), 0);
    assert_eq!(count_for(TextPath::arc([f32::NAN, 50.0], 50.0, 0.0, PI)), 0);
}

#[test]
fn view_box_scales_path_and_rich_spans_preserve_colors() {
    struct S {
        w: f32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let tp = TextPath::new(Path::new().move_to([0.0, 50.0]).line_to([100.0, 50.0]))
            .anchor(TextAnchor::Middle)
            .start_offset_frac(0.5)
            .view_box(100.0, 100.0);
        col().child(
            rich("RED BLUE", vec![Span::new(0, 3).color(RED), Span::new(4, 8).color(BLUE)])
                .key("rich-vb")
                .font(TextStyle::new(16.0, 600.0))
                .size(s.w, 100.0)
                .text_path(tp),
        )
    }

    let mut rt_100 = Runtime::new(S { w: 100.0 }, view, (300.0, 120.0), Env::new(true, 1.0));
    rt_100.frame(0.0);
    let g100 = glyph_instances(&rt_100);
    let mid_100 = (glyph_center_x(g100.first().unwrap()) + glyph_center_x(g100.last().unwrap())) * 0.5;

    let mut rt_200 = Runtime::new(S { w: 200.0 }, view, (300.0, 120.0), Env::new(true, 1.0));
    rt_200.frame(0.0);
    let g200 = glyph_instances(&rt_200);
    let mid_200 = (glyph_center_x(g200.first().unwrap()) + glyph_center_x(g200.last().unwrap())) * 0.5;

    assert!((mid_100 - 50.0).abs() < 6.0, "100pt view_box midpoint ≈ 50, got {mid_100}");
    assert!((mid_200 - 100.0).abs() < 6.0, "200pt stretched view_box midpoint ≈ 100, got {mid_200}");

    // First 3 glyphs ("RED") are red, last 4 glyphs ("BLUE") are blue.
    assert_eq!(g200.len(), 7, "7 non-space glyphs in 'RED BLUE'");
    for g in &g200[..3] {
        assert!(g.fill[0] > 0.9 && g.fill[2] < 0.1, "expected red span glyph: {:?}", g.fill);
    }
    for g in &g200[3..] {
        assert!(g.fill[2] > 0.9 && g.fill[0] < 0.1, "expected blue span glyph: {:?}", g.fill);
    }
}

#[test]
fn lcd_smoothing_falls_back_to_grayscale_and_restores_state() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().child(
            text("ARC")
                .key("lcd-arc")
                .font(TextStyle::new(20.0, 500.0))
                .size(200.0, 200.0)
                .text_path(TextPath::arc([100.0, 100.0], 70.0, -2.2, -0.9).anchor(TextAnchor::Middle).start_offset_frac(0.5)),
        )
    }

    let mut rt = Runtime::new((), view, (220.0, 220.0), Env::new(true, 1.0));
    rt.text.set_font_smoothing(FontSmoothing::WindfoilRgb);
    rt.text.atlas.lcd = true;
    rt.text.atlas.lcd_wanted = true;
    rt.frame(0.0);

    let gs = glyph_instances(&rt);
    assert_eq!(gs.len(), 3);
    assert!(gs.iter().all(|g| g.radii[0] == 0.0), "curved glyphs must never carry LCD radii flag");
    assert!(rt.text.atlas.lcd, "atlas.lcd must be restored after painting text_path");
    assert!(rt.text.atlas.lcd_wanted, "atlas.lcd_wanted must be restored after painting text_path");
}

#[test]
fn accessibility_exposes_single_label_node_with_no_text_runs() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().child(
            text("2026-12-10")
                .key("date-arc")
                .selectable(true)
                .font(TextStyle::new(16.0, 500.0))
                .size(220.0, 220.0)
                .text_path(
                    TextPath::arc([110.0, 110.0], 80.0, -2.5, -0.6)
                        .anchor(TextAnchor::Middle)
                        .start_offset_frac(0.5),
                ),
        )
    }

    let mut rt = Runtime::new((), view, (240.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let tree = rt.accessibility_tree();
    let matches: Vec<_> = tree
        .nodes
        .iter()
        .filter(|(_, n)| n.author_id() == Some("date-arc"))
        .collect();
    assert_eq!(matches.len(), 1, "expected exactly one accessible node for curved text");
    let (_, node) = matches[0];
    assert_eq!(node.role(), accesskit::Role::Label);
    assert_eq!(node.value(), Some("2026-12-10"));
    assert!(node.children().is_empty(), "curved text node must not split into child nodes");

    let text_runs = tree
        .nodes
        .iter()
        .filter(|(_, n)| n.role() == accesskit::Role::TextRun)
        .count();
    assert_eq!(text_runs, 0, "non-selectable curved text must not emit per-glyph/line TextRuns");
}