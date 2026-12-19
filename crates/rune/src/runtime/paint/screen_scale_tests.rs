//! Deterministic tests for screen-unit scaling (`ScaleMode`, `ScreenScale`,
//! `El::live_scale_screen`, `El::scale_mode`, `El::non_scaling_strokes`, `El::screen_text`,
//! issue #4550).

use std::mem::size_of;

use super::{Inh, InhCold, InhMod, inh_keys};
use crate::el::{ScreenUnitOverride, Visual};
use crate::render::cpu_boot::{CpuPainter, Scene, Target};
use crate::render::Instance;
use crate::runtime::commit::memo_reuse::same_visual;
use crate::runtime::types::Node;
use crate::{
    Color, Cx, El, Env, LineCap, Live, Runtime, ScaleMode, ScreenScale, Shape, TextStyle, Tx, el,
    text,
};

const VIEW: (f32, f32) = (960.0, 600.0);
const PLAN: (f32, f32) = (1600.0, 1000.0);
const STROKE_PT: f32 = 1.0;
const LABEL_PT: f32 = 14.0;
const BG: Color = Color { r: 0.04, g: 0.05, b: 0.06, a: 1.0 };
const LINE: Color = Color { r: 0.82, g: 0.84, b: 0.88, a: 1.0 };
const LABELS: [(&str, [f32; 2]); 6] = [
    ("Hamburgefonstiv", [48.0, 60.0]),
    ("Living room 24.5 m²", [420.0, 180.0]),
    ("Section A–A", [660.0, 420.0]),
    ("Grid 1200 × 800", [180.0, 470.0]),
    ("Level 1", [780.0, 90.0]),
    ("Door D-07", [520.0, 520.0]),
];

fn build_plan_shape(strokes: usize) -> Shape {
    let mut shape = Shape::with_capacity(strokes);
    let cols = (strokes as f64).sqrt().ceil().max(1.0) as usize;
    let (dw, dh) = (PLAN.0 / cols as f32, PLAN.1 / cols as f32);
    for i in 0..strokes {
        let (cx, cy) = (
            (i % cols) as f32 * dw + dw * 0.1,
            (i / cols) as f32 * dh + dh * 0.1,
        );
        let (dx, dy) = if i.is_multiple_of(2) { (dw * 0.8, 0.0) } else { (0.0, dh * 0.8) };
        shape = shape.line([cx, cy], [cx + dx, cy + dy], STROKE_PT, LineCap::Butt, LINE);
    }
    shape
}

fn median(mut values: Vec<f32>) -> f32 {
    assert!(!values.is_empty(), "expected non-empty sample list");
    values.sort_by(f32::total_cmp);
    values[values.len() / 2]
}

fn idx_of<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node with key {key:?}"))
}

fn segment_widths(instances: &[Instance]) -> Vec<f32> {
    instances
        .iter()
        .filter(|inst| inst.kind() == Some(crate::render::Kind::Segment))
        .map(|inst| inst.params[0] * 2.0)
        .collect()
}

fn glyph_heights(instances: &[Instance]) -> Vec<f32> {
    instances
        .iter()
        .filter(|inst| inst.kind() == Some(crate::render::Kind::Glyph))
        .map(|inst| inst.rect[3])
        .collect()
}

fn assert_instances_identical(actual: &[Instance], expected: &[Instance], label: &str) {
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(actual),
        bytemuck::cast_slice::<Instance, u8>(expected),
        "{label}: instances differ (actual len={}, expected len={})",
        actual.len(),
        expected.len(),
    );
}

fn normalize_glyph_atlas_origin(instances: &[Instance]) -> Vec<Instance> {
    instances
        .iter()
        .copied()
        .map(|mut inst| {
            // Atlas shelf allocation origin (`uv[0..2]`) depends on prior rasterization history
            // across different zoom scales; keep mask size (`uv[2..4]`) and every other field exact.
            if inst.kind() == Some(crate::render::Kind::Glyph) && inst.radii[3] == 0.0 {
                inst.uv[0] = 0.0;
                inst.uv[1] = 0.0;
            }
            inst
        })
        .collect()
}

#[test]
fn struct_sizes_override_tristate_and_memo_same_visual() {
    assert_eq!(size_of::<El>(), 160);
    assert_eq!(size_of::<Visual>(), 32);
    #[cfg(target_pointer_width = "64")]
    assert!(size_of::<Node>() <= 104);
    assert!(size_of::<Tx>() <= 400, "Tx grew past 400 bytes: {}", size_of::<Tx>());
    assert!(size_of::<Inh>() <= 96, "Inh grew past 96 bytes: {}", size_of::<Inh>());
    assert_eq!(size_of::<ScreenUnitOverride>(), 1);

    assert_eq!(ScaleMode::default(), ScaleMode::Layer);
    assert_eq!(ScreenScale::default(), ScreenScale::NONE);
    assert!(!ScreenScale::NONE.any());
    assert!(ScreenScale::STROKES.any());
    assert!(ScreenScale::TEXT.any());
    assert!(ScreenScale::ALL.any());

    let mut ov = ScreenUnitOverride::INHERIT;
    assert_eq!(ov.resolve(ScreenScale::NONE), ScreenScale::NONE);
    assert_eq!(ov.resolve(ScreenScale::ALL), ScreenScale::ALL);

    ov.set_strokes(true);
    assert_eq!(ov.resolve(ScreenScale::NONE), ScreenScale::STROKES);
    assert_eq!(ov.resolve(ScreenScale::TEXT), ScreenScale::ALL);

    ov.set_strokes(false);
    assert_eq!(ov.resolve(ScreenScale::ALL), ScreenScale::TEXT);

    ov.set_text(false);
    assert_eq!(ov.resolve(ScreenScale::ALL), ScreenScale::NONE);

    // Untouched element must not allocate VisualCold.
    let plain = el();
    assert!(plain.vis.cold.is_empty());

    let strokes = el().non_scaling_strokes(true);
    let text_only = el().screen_text(true);
    let both = el().scale_mode(ScaleMode::ScreenUnits);
    let reset = el().scale_mode(ScaleMode::Layer);
    assert!(!same_visual(&plain.vis, &strokes.vis));
    assert!(!same_visual(&plain.vis, &text_only.vis));
    assert!(!same_visual(&strokes.vis, &both.vis));
    assert!(!same_visual(&plain.vis, &reset.vis));
    assert!(same_visual(
        &both.vis,
        &el().non_scaling_strokes(true).screen_text(true).vis,
    ));
}

#[test]
fn sweep_1x_to_025x_keeps_strokes_and_glyphs_in_screen_units() {
    struct State {
        zoom: Live<f32>,
        shape: Shape,
        use_scale_mode: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let base = el().key("camera").size(VIEW.0, VIEW.1);
        let mut camera = if s.use_scale_mode {
            base.live_scale(&s.zoom).scale_mode(ScaleMode::ScreenUnits)
        } else {
            base.live_scale_screen(&s.zoom, ScreenScale::ALL)
        };
        camera = camera.child(el().key("plan").size(PLAN.0, PLAN.1).shape(s.shape.clone()));
        for (i, (label, at)) in LABELS.iter().enumerate() {
            camera = camera.child(
                text(*label)
                    .key(format!("label-{i}"))
                    .font(TextStyle::new(LABEL_PT, 400.0))
                    .color(LINE)
                    .pin(Some(at[0]), Some(at[1]), None, None),
            );
        }
        el().size(VIEW.0, VIEW.1).fill(BG).clip_rounded(0.0).child(camera)
    }

    let shape = build_plan_shape(64);
    let zoom_a = Live::new(1.0);
    let zoom_b = Live::new(1.0);
    let mut rt = Runtime::new(
        State { zoom: zoom_a.clone(), shape: shape.clone(), use_scale_mode: false },
        view,
        VIEW,
        Env::new(true, 1.0),
    );
    let mut rt_mode = Runtime::new(
        State { zoom: zoom_b.clone(), shape, use_scale_mode: true },
        view,
        VIEW,
        Env::new(true, 1.0),
    );

    rt.frame(0.0);
    rt_mode.frame(0.0);
    assert_instances_identical(
        &rt.core().instances,
        &rt_mode.core().instances,
        "1.0x initial live_scale_screen vs scale_mode(ScreenUnits)",
    );

    let baseline_segs: Vec<[f32; 4]> = rt
        .core()
        .instances
        .iter()
        .filter(|inst| inst.kind() == Some(crate::render::Kind::Segment))
        .map(|inst| inst.radii)
        .collect();
    assert_eq!(baseline_segs.len(), 64);

    let baseline_widths = segment_widths(&rt.core().instances);
    for &w in &baseline_widths {
        assert!((w - STROKE_PT).abs() <= 1e-4, "1x stroke width expected 1.0, got {w}");
    }

    let baseline_glyphs = glyph_heights(&rt.core().instances);
    assert!(!baseline_glyphs.is_empty(), "expected visible glyph quads at 1.0x");
    let baseline_glyph_median = median(baseline_glyphs.clone());
    let baseline_glyph_max = baseline_glyphs.iter().copied().fold(0.0f32, f32::max);

    let baseline_labels: Vec<[f32; 4]> = (0..LABELS.len())
        .map(|i| rt.core().paint.drawn[idx_of(&rt, &format!("label-{i}"))])
        .collect();

    let steps = 16usize;
    let pivot = [VIEW.0 * 0.5, VIEW.1 * 0.5];
    let mut last_live_glyph_median = baseline_glyph_median;
    let mut last_live_stroke = STROKE_PT;

    for step in 1..=steps {
        let t = step as f32 / steps as f32;
        let k = 1.0 + (0.25 - 1.0) * t;
        zoom_a.set(k);
        zoom_b.set(k);
        rt.frame(1.0 / 60.0);
        rt_mode.frame(1.0 / 60.0);

        assert_instances_identical(
            &rt.core().instances,
            &rt_mode.core().instances,
            &format!("step {step} ({k:.4}x) parity"),
        );

        // (1) Emitted stroke widths stay 1.0 px while endpoints follow `k` about camera centre.
        let segs: Vec<&Instance> = rt
            .core()
            .instances
            .iter()
            .filter(|inst| inst.kind() == Some(crate::render::Kind::Segment))
            .collect();
        assert_eq!(segs.len(), 64, "step {step}: all plan strokes emitted");
        for (si, seg) in segs.iter().enumerate() {
            let w = seg.params[0] * 2.0;
            assert!(
                (w - STROKE_PT).abs() <= 1e-4,
                "step {step} ({k:.4}x) seg {si}: stroke_px={w}, expected {STROKE_PT}"
            );
            let b = baseline_segs[si];
            let exp_ax = pivot[0] + (b[0] - pivot[0]) * k;
            let exp_ay = pivot[1] + (b[1] - pivot[1]) * k;
            let exp_bx = pivot[0] + (b[2] - pivot[0]) * k;
            let exp_by = pivot[1] + (b[3] - pivot[1]) * k;
            assert!(
                (seg.radii[0] - exp_ax).abs() <= 0.6
                    && (seg.radii[1] - exp_ay).abs() <= 0.6
                    && (seg.radii[2] - exp_bx).abs() <= 0.6
                    && (seg.radii[3] - exp_by).abs() <= 0.6,
                "step {step} ({k:.4}x) seg {si}: endpoints {:?} did not track scaled {:?}",
                seg.radii,
                [exp_ax, exp_ay, exp_bx, exp_by],
            );
        }
        last_live_stroke = segs[0].params[0] * 2.0;

        // (2) Glyph screen heights stay constant while label anchor positions follow `k`.
        let gh = glyph_heights(&rt.core().instances);
        let med = median(gh.clone());
        let mx = gh.iter().copied().fold(0.0f32, f32::max);
        assert_eq!(
            med, baseline_glyph_median,
            "step {step} ({k:.4}x): median glyph height drifted from {baseline_glyph_median} to {med}"
        );
        assert_eq!(
            mx, baseline_glyph_max,
            "step {step} ({k:.4}x): max glyph height drifted from {baseline_glyph_max} to {mx}"
        );
        last_live_glyph_median = med;

        for (li, base_r) in baseline_labels.iter().enumerate() {
            let idx = idx_of(&rt, &format!("label-{li}"));
            let dr = rt.core().paint.drawn[idx];
            assert!(
                (dr[2] - base_r[2]).abs() <= 0.05 && (dr[3] - base_r[3]).abs() <= 0.05,
                "step {step} ({k:.4}x) label-{li}: box size {:?} changed from 1x {:?}",
                [dr[2], dr[3]],
                [base_r[2], base_r[3]],
            );
            let base_c = [base_r[0] + base_r[2] * 0.5, base_r[1] + base_r[3] * 0.5];
            let exp_c = [
                pivot[0] + (base_c[0] - pivot[0]) * k,
                pivot[1] + (base_c[1] - pivot[1]) * k,
            ];
            let cur_c = [dr[0] + dr[2] * 0.5, dr[1] + dr[3] * 0.5];
            assert!(
                (cur_c[0] - exp_c[0]).abs() <= 0.1 && (cur_c[1] - exp_c[1]).abs() <= 0.1,
                "step {step} ({k:.4}x) label-{li}: centre {cur_c:?} expected {exp_c:?}",
            );
            assert_eq!(rt.core().paint.drawn_scale_at(idx), 1.0);
        }
    }

    // Settled frame (well past STATIC_SCALE_SETTLE = 0.1s): no stroke or text pop.
    rt.frame(0.25);
    let settled_widths = segment_widths(&rt.core().instances);
    for &w in &settled_widths {
        assert!((w - last_live_stroke).abs() <= 1e-4, "settled stroke popped: {w} vs {last_live_stroke}");
    }
    let settled_glyph_median = median(glyph_heights(&rt.core().instances));
    assert_eq!(
        settled_glyph_median, last_live_glyph_median,
        "settled glyph median popped from {last_live_glyph_median} to {settled_glyph_median}"
    );
    assert!(!rt.frame(1.0 / 60.0), "runtime must settle idle after zoom stops");
}

#[test]
fn default_live_scale_without_screen_units_is_unchanged() {
    struct State {
        zoom: Live<f32>,
        shape: Shape,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        el().size(VIEW.0, VIEW.1).fill(BG).child(
            el().key("camera")
                .size(VIEW.0, VIEW.1)
                .live_scale(&s.zoom)
                .child(el().size(200.0, 200.0).shape(s.shape.clone()))
                .child(
                    text("Hamburgefonstiv")
                        .key("label")
                        .font(TextStyle::new(LABEL_PT, 400.0))
                        .color(LINE)
                        .pin(Some(48.0), Some(60.0), None, None),
                ),
        )
    }

    let zoom = Live::new(1.0);
    let shape = Shape::new().line([10.0, 10.0], [190.0, 10.0], 1.0, LineCap::Butt, LINE);
    let mut rt = Runtime::new(State { zoom: zoom.clone(), shape }, view, VIEW, Env::new(true, 1.0));

    rt.frame(0.0);
    let w1 = segment_widths(&rt.core().instances)[0];
    let g1 = median(glyph_heights(&rt.core().instances));
    assert!((w1 - 1.0).abs() <= 1e-4);

    zoom.set(0.25);
    rt.frame(0.016);
    let w_live = segment_widths(&rt.core().instances)[0];
    assert!((w_live - 0.25).abs() <= 1e-4, "default live_scale must scale stroke to 0.25, got {w_live}");

    rt.frame(0.25);
    let w_settled = segment_widths(&rt.core().instances)[0];
    let g_settled = median(glyph_heights(&rt.core().instances));
    assert!((w_settled - 0.25).abs() <= 1e-4);
    assert!(g_settled < g1 * 0.75, "default live_scale text must shrink at 0.25x: {g_settled} vs {g1}");
    assert!((rt.core().paint.drawn_scale_at(idx_of(&rt, "label")) - 0.25).abs() <= 1e-5);
}

#[test]
fn non_scaling_strokes_preserves_borders_dashes_outlines_while_scaling_shape_radii() {
    fn view(z: &Live<f32>, _: &mut Cx<Live<f32>>) -> El {
        let shape = Shape::new()
            .line([0.0, 10.0], [100.0, 10.0], 1.5, LineCap::Butt, Color::WHITE)
            .rounded_rect([0.0, 20.0, 80.0, 40.0], 12.0, Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 });
            el().size(400.0, 300.0)
                .origin(0.0, 0.0)
                .live_scale_screen(z, ScreenScale::STROKES)
                .child(
                    el().key("solid_box")
                        .size(100.0, 80.0)
                        .pin(Some(10.0), Some(10.0), None, None)
                        .radius(16.0)
                        .fill(Color { r: 0.1, g: 0.2, b: 0.3, a: 1.0 })
                        .border(2.0, Color::WHITE)
                        .outline(2.0, 3.0, Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 }),
                )
                .child(
                    el().key("dashed_box")
                        .size(100.0, 80.0)
                        .pin(Some(130.0), Some(10.0), None, None)
                        .border(1.0, Color::WHITE)
                        .border_dash(6.0, 4.0)
                        .border_dash_phase(2.0),
                )
                .child(
                    el().key("sides_box")
                        .size(100.0, 80.0)
                        .pin(Some(10.0), Some(110.0), None, None)
                        .border_sides([1.0, 2.0, 3.0, 4.0], Color::WHITE),
                )
                .child(
                    el().key("shape_box")
                        .size(100.0, 80.0)
                        .pin(Some(130.0), Some(110.0), None, None)
                        .shape(shape),
                )
    }
    for env_scale in [1.0f32, 2.0] {
        let zoom = Live::new(0.25);
        let mut rt = Runtime::new(zoom, view, (400.0, 300.0), Env::new(true, env_scale));
        rt.frame(0.0);
        let insts = &rt.core().instances;

        // Shape stroke stays `1.5 * env_scale` device px.
        let seg = insts.iter().find(|i| i.kind() == Some(crate::render::Kind::Segment)).expect("segment");
        assert!(
            (seg.params[0] * 2.0 - 1.5 * env_scale).abs() <= 1e-4,
            "s={env_scale}: stroke width={}",
            seg.params[0] * 2.0
        );

        // Filled Shape::rounded_rect corner radius still scales by `0.25 * env_scale`.
        let shape_rect = insts
            .iter()
            .find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.fill[0] < 0.01 && i.fill[1] < 0.01 && i.fill[2] > 0.99)
            .expect("shape rounded rect");
        assert!(
            (shape_rect.radii[0] - 12.0 * 0.25 * env_scale).abs() <= 1e-3,
            "s={env_scale}: shape rect radius must scale, got {}",
            shape_rect.radii[0]
        );
        assert!((shape_rect.rect[2] - 80.0 * 0.25 * env_scale).abs() <= 0.1);

        // Solid box: corner radii scale (`16 * 0.25 * s`), border width stays `2 * s`.
        let solid = insts
            .iter()
            .find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.fill[3] > 0.5 && i.border[3] > 0.5)
            .expect("solid bordered box");
        assert!((solid.params[0] - 2.0 * env_scale).abs() <= 1e-4, "border width={}", solid.params[0]);
        assert!((solid.radii[0] - 16.0 * 0.25 * env_scale).abs() <= 1e-3, "box radius={}", solid.radii[0]);

        // Outline: width stays `2 * s` and expands rect by `offset(3*s) + width(2*s) = 5*s`.
        let outline = insts
            .iter()
            .find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.fill == [0.0; 4] && i.border[0] > 0.9 && i.border[1] < 0.1)
            .expect("outline");
        assert!((outline.params[0] - 2.0 * env_scale).abs() <= 1e-4);
        assert!(
            ((outline.rect[2] - solid.rect[2]) - 10.0 * env_scale).abs() <= 0.1,
            "outline expansion={}",
            outline.rect[2] - solid.rect[2]
        );

        // Dashed border: width `1 * s`, uv `[6*s, 4*s, 2*s, 0]`.
        let dashed = insts.iter().find(|i| i.kind() == Some(crate::render::Kind::Dashed)).expect("dashed");
        assert!((dashed.params[0] - env_scale).abs() <= 1e-4);
        assert!((dashed.uv[0] - 6.0 * env_scale).abs() <= 1e-4);
        assert!((dashed.uv[1] - 4.0 * env_scale).abs() <= 1e-4);
        assert!((dashed.uv[2] - 2.0 * env_scale).abs() <= 1e-4);

        // Per-side border widths stay `[1*s, 2*s, 3*s, 4*s]`.
        let sides = insts
            .iter()
            .find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.fill == [0.0; 4] && i.uv[3] > 0.5)
            .expect("border_sides");
        for (a, exp) in sides.uv.iter().zip([1.0, 2.0, 3.0, 4.0]) {
            assert!((*a - exp * env_scale).abs() <= 1e-4, "side={a}, exp={}", exp * env_scale);
        }
    }
}

#[test]
fn nested_scales_static_scale_and_per_element_overrides() {
    fn view(z: &Live<f32>, _: &mut Cx<Live<f32>>) -> El {
        let line_shape = Shape::new().line([0.0, 0.0], [100.0, 0.0], 2.0, LineCap::Butt, Color::WHITE);
        el().size(400.0, 300.0)
            .origin(0.0, 0.0)
            .live_scale_screen(z, ScreenScale::ALL)
            .child(
                // Nested static El::scale(0.5) => effective scale 0.25.
                el().size(400.0, 300.0)
                    .pin(Some(0.0), Some(0.0), None, None)
                    .origin(0.0, 0.0)
                    .scale(0.5)
                    .child(el().key("inherited_line").size(100.0, 10.0).shape(line_shape.clone()))
                    .child(
                        el().key("optout_line")
                            .size(100.0, 10.0)
                            .non_scaling_strokes(false)
                            .shape(line_shape.clone()),
                    )
                    .child(
                        text("Map label")
                            .key("inherited_text")
                            .origin(0.0, 0.0)
                            .pin(Some(200.0), Some(100.0), None, None),
                    )
                    .child(
                        text("Title block")
                            .key("optout_text")
                            .screen_text(false)
                            .origin(0.0, 0.0)
                            .pin(Some(200.0), Some(140.0), None, None),
                    )
                    .child(
                        el().scale_mode(ScaleMode::Layer)
                            .child(el().key("layer_line").size(100.0, 10.0).shape(line_shape.clone()))
                            .child(
                                text("Layer text")
                                    .key("layer_text")
                                    .origin(0.0, 0.0)
                                    .pin(Some(200.0), Some(180.0), None, None),
                            ),
                    ),
            )
            // Also verify per-element opt-in under a plain static El::scale(0.5).
            .child(
                el().size(400.0, 300.0)
                    .pin(Some(0.0), Some(0.0), None, None)
                    .scale_mode(ScaleMode::Layer)
                    .scale(0.5)
                    .origin(0.0, 0.0)
                    .child(
                        el().key("optin_line")
                            .size(100.0, 10.0)
                            .non_scaling_strokes(true)
                            .shape(line_shape.clone()),
                    )
                    .child(
                        text("Opt-in label")
                            .key("optin_text")
                            .screen_text(true)
                            .origin(0.0, 0.0)
                            .pin(Some(100.0), Some(200.0), None, None),
                    ),
            )
    }
    let outer = Live::new(0.5);
    let mut rt = Runtime::new(outer, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let widths = segment_widths(&rt.core().instances);
    assert_eq!(widths.len(), 4, "expected 4 line segments, got {widths:?}");
    // inherited_line: stays 2.0 px at 0.25x effective scale.
    assert!((widths[0] - 2.0).abs() <= 1e-4, "inherited_line={}", widths[0]);
    // optout_line: scaled 2.0 * 0.25 = 0.5 px.
    assert!((widths[1] - 0.5).abs() <= 1e-4, "optout_line={}", widths[1]);
    // layer_line: reset to Layer => 2.0 * 0.25 = 0.5 px.
    assert!((widths[2] - 0.5).abs() <= 1e-4, "layer_line={}", widths[2]);
    // optin_line: explicitly opted back in under static scale => 2.0 px.
    assert!((widths[3] - 2.0).abs() <= 1e-4, "optin_line={}", widths[3]);

    // Check segment length scaling on inherited_line: 100 * 0.25 = 25 px.
    let seg0 = rt.core().instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Segment)).expect("inherited segment");
    assert!((seg0.radii[2] - seg0.radii[0] - 25.0).abs() <= 0.1);

    let inh_t = idx_of(&rt, "inherited_text");
    let out_t = idx_of(&rt, "optout_text");
    let lay_t = idx_of(&rt, "layer_text");
    let in_t = idx_of(&rt, "optin_text");

    assert_eq!(rt.core().paint.drawn_scale_at(inh_t), 1.0);
    assert!((rt.core().paint.drawn[inh_t][0] - 50.0).abs() <= 0.1, "200 * 0.25 = 50");
    assert!((rt.core().paint.drawn[inh_t][1] - 25.0).abs() <= 0.1, "100 * 0.25 = 25");

    assert!((rt.core().paint.drawn_scale_at(out_t) - 0.25).abs() <= 1e-5);
    assert!((rt.core().paint.drawn_scale_at(lay_t) - 0.25).abs() <= 1e-5);
    assert_eq!(rt.core().paint.drawn_scale_at(in_t), 1.0);
}

#[test]
fn screen_text_origin_own_chip_parent_scaling_and_hit_testing() {
    struct State {
        zoom: Live<f32>,
        clicks: usize,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        el().size(400.0, 300.0)
            .origin(0.0, 0.0)
            .live_scale_screen(&s.zoom, ScreenScale::TEXT)
            .child(
                // Parent background still scales to 0.25x.
                el().key("parent_bg")
                    .size(200.0, 100.0)
                    .fill(Color { r: 0.2, g: 0.2, b: 0.2, a: 1.0 })
                    .pin(Some(80.0), Some(40.0), None, None),
            )
            .child(
                // Top-left anchored chip stays 100x32 at scaled top-left (200*0.25, 80*0.25) = (50, 20).
                text("Chip")
                    .key("tl_chip")
                    .size(100.0, 32.0)
                    .origin(0.0, 0.0)
                    .fill(Color { r: 0.1, g: 0.5, b: 0.2, a: 1.0 })
                    .border(2.0, Color::WHITE)
                    .pin(Some(200.0), Some(80.0), None, None)
                    .on_press(|st: &mut State| st.clicks += 1),
            )
            .child(
                // Default centre-anchored chip stays 100x32 centred at (250*0.25, 216*0.25) = (62.5, 54).
                text("Centred")
                    .key("center_chip")
                    .size(100.0, 32.0)
                    .pin(Some(200.0), Some(200.0), None, None),
            )
    }

    let zoom = Live::new(0.25);
    let mut rt = Runtime::new(State { zoom, clicks: 0 }, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let pbg = rt.core().paint.drawn[idx_of(&rt, "parent_bg")];
    assert!((pbg[0] - 20.0).abs() <= 0.1 && (pbg[2] - 50.0).abs() <= 0.1 && (pbg[3] - 25.0).abs() <= 0.1);

    let tl = rt.core().paint.drawn[idx_of(&rt, "tl_chip")];
    assert!(
        (tl[0] - 50.0).abs() <= 0.1
            && (tl[1] - 20.0).abs() <= 0.1
            && (tl[2] - 100.0).abs() <= 0.1
            && (tl[3] - 32.0).abs() <= 0.1,
        "tl_chip drawn={tl:?}"
    );

    let cc = rt.core().paint.drawn[idx_of(&rt, "center_chip")];
    assert!(
        (cc[2] - 100.0).abs() <= 0.1
            && (cc[3] - 32.0).abs() <= 0.1
            && (cc[0] + cc[2] * 0.5 - 62.5).abs() <= 0.1
            && (cc[1] + cc[3] * 0.5 - 54.0).abs() <= 0.1,
        "center_chip drawn={cc:?}"
    );

    // Click at (130, 36): inside 1x tl_chip [50..150, 20..52], well outside shrunk 0.25x [50..75, 20..28].
    assert!(rt.contains("tl_chip", 130.0, 36.0), "1x screen_text chip must contain (130, 36)");
    assert!(!rt.contains("tl_chip", 160.0, 36.0), "point past 1x screen_text chip must miss");
    rt.pointer_move(130.0, 36.0);
    rt.pointer_down(130.0, 36.0);
    rt.pointer_up(130.0, 36.0);
    rt.frame(0.0);
    assert_eq!(rt.state.clicks, 1, "hit testing must match the 1x screen_text chip rect");

    // Click just outside 1x tl_chip [50..150, 20..52]: must not trigger on_press.
    rt.pointer_move(160.0, 36.0);
    rt.pointer_down(160.0, 36.0);
    rt.pointer_up(160.0, 36.0);
    rt.frame(0.0);
    assert_eq!(rt.state.clicks, 1, "click outside 1x screen_text chip must not fire");
}

#[test]
fn zero_scale_collapses_strokes_and_text_cleanly() {
    fn view(z: &Live<f32>, _: &mut Cx<Live<f32>>) -> El {
        let shape = Shape::new().line([0.0, 0.0], [50.0, 0.0], 2.0, LineCap::Butt, Color::WHITE);
        el().size(200.0, 200.0)
            .live_scale_screen(z, ScreenScale::ALL)
            .child(el().size(50.0, 50.0).shape(shape))
            .child(text("Hidden").key("lbl").size(80.0, 20.0))
    }
    let zoom = Live::new(0.0);
    let mut rt = Runtime::new(zoom, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for w in segment_widths(&rt.core().instances) {
        assert_eq!(w, 0.0, "zero scale must not emit stray screen-width strokes");
    }
    let lbl = rt.core().paint.drawn[idx_of(&rt, "lbl")];
    assert_eq!((lbl[2], lbl[3]), (0.0, 0.0), "zero scale must collapse text box");
}

#[test]
fn el_cache_skips_elision_on_zoom_keeps_pan_hit_and_overhang_with_cpu_painter() {
    struct State {
        zoom: Live<f32>,
        pan: Live<[f32; 2]>,
        descendant_only: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let shape = Shape::new().line([4.0, 16.0], [44.0, 16.0], 1.0, LineCap::Butt, Color::WHITE);
        let label = text("Wide map label")
            .size(120.0, 18.0)
            .origin(0.0, 0.0)
            .fill(Color { r: 0.2, g: 0.2, b: 0.25, a: 1.0 })
            .color(Color::WHITE)
            .pin(Some(4.0), Some(4.0), None, None);
        let stroke_el = el().size(48.0, 32.0).shape(shape);
        let cached = el()
            .key("cached")
            .size(48.0, 32.0)
            .cache()
            .fill(Color { r: 0.15, g: 0.25, b: 0.4, a: 1.0 })
            .child(if s.descendant_only { stroke_el.non_scaling_strokes(true) } else { stroke_el })
            .child(if s.descendant_only { label.screen_text(true) } else { label });
        let cam = el()
            .size(160.0, 120.0)
            .origin(0.0, 0.0)
            .live_offset(&s.pan);
        let cam = if s.descendant_only {
            cam.live_scale(&s.zoom)
        } else {
            cam.live_scale_screen(&s.zoom, ScreenScale::ALL)
        };
        el().size(240.0, 160.0).fill(BG).child(cam.child(cached))
    }

    for descendant_only in [false, true] {
        let zoom = Live::new(1.0);
        let pan = Live::new([0.0, 0.0]);
        let mut rt = Runtime::new(
            State { zoom: zoom.clone(), pan: pan.clone(), descendant_only },
            view,
            (240.0, 160.0),
            Env::new(true, 1.0),
        );
        let mut painter = CpuPainter::new(1);
        let mut buf = vec![0u8; 240 * 160 * 4];

        let paint_frame = |rt: &mut Runtime<State>, painter: &mut CpuPainter, buf: &mut [u8]| {
            let core = rt.core();
            let scene = Scene::new(&core.instances, &core.text.atlas, &core.images, (240, 160), core.clear_color());
            let painted = painter.paint(&scene, &mut Target::new(buf, 240, 160)).expect("cpu paint");
            assert!(painted.dirty_tiles > 0 || !buf.is_empty());
            painter.sync_resident_caches(&mut rt.core_mut().text.atlas.resident_caches);
            painter.layer_cache_stats()
        };

        // Frame 1: initial raster at 1.0x.
        rt.frame(0.0);
        let s1 = paint_frame(&mut rt, &mut painter, &mut buf);
        assert_eq!((s1.misses, s1.hits), (1, 0), "descendant_only={descendant_only} frame 1");

        // Frame 2: pure live_offset pan at constant 1.0x => MUST hit cache.
        pan.set([12.0, 8.0]);
        rt.frame(0.016);
        let s2 = paint_frame(&mut rt, &mut painter, &mut buf);
        assert_eq!((s2.misses, s2.hits), (1, 1), "descendant_only={descendant_only} pan at 1.0x must elide");

        // Frame 3: live_scale zoom to 0.25x => MUST skip elision and re-rasterize exact geometry.
        zoom.set(0.25);
        rt.frame(0.016);
        // Verify ancestor cache marker covers the overhanging 1x label (120 px wide vs 48*0.25 = 12 px box).
        let marker = rt
            .core()
            .instances
            .iter()
            .find(|i| i.kind() == Some(crate::render::Kind::Layer) && i.params[3] == 1.0)
            .expect("cache marker");
        assert!(
            marker.rect[2] >= 120.0,
            "descendant_only={descendant_only}: cache marker width {} must include 1x label overhang",
            marker.rect[2]
        );
        let s3 = paint_frame(&mut rt, &mut painter, &mut buf);
        assert_eq!(
            (s3.misses, s3.hits),
            (2, 1),
            "descendant_only={descendant_only} zoom must skip cache elision"
        );

        // Frame 4: pure live_offset pan at constant 0.25x => MUST hit cache again.
        pan.set([24.0, 16.0]);
        rt.frame(0.016);
        let s4 = paint_frame(&mut rt, &mut painter, &mut buf);
        assert_eq!((s4.misses, s4.hits), (2, 2), "descendant_only={descendant_only} pan at 0.25x must elide");

        // Confirm CpuPainter wrote non-background pixels inside the painted frame.
        assert!(buf.chunks_exact(4).any(|px| px[0] > 40 || px[1] > 40 || px[2] > 40));
    }
}

#[test]
fn paint_keep_inh_key_and_toggle_match_fresh_runtime() {
    let base_inh = Inh::default();
    let modes = [ScreenScale::NONE, ScreenScale::STROKES, ScreenScale::TEXT, ScreenScale::ALL];
    let keys: Vec<(u64, u64)> = modes
        .iter()
        .map(|&m| {
            let mut c = InhCold::DEFAULT;
            c.screen_units = m;
            inh_keys(&base_inh, &InhMod::DEFAULT, &c, false, (crate::render::NO_CLIP, crate::render::NO_CLIP))
        })
        .collect();
    for i in 0..keys.len() {
        for j in (i + 1)..keys.len() {
            assert_ne!(keys[i].0, keys[j].0, "full inh key collision for {:?} vs {:?}", modes[i], modes[j]);
            assert_ne!(keys[i].1, keys[j].1, "base inh key collision for {:?} vs {:?}", modes[i], modes[j]);
        }
    }

    struct State {
        mode: ScreenScale,
        zoom: Live<f32>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let shape = Shape::new().line([10.0, 10.0], [110.0, 10.0], 2.0, LineCap::Butt, Color::WHITE);
        el().size(300.0, 200.0)
            .origin(0.0, 0.0)
            .live_scale_screen(&s.zoom, s.mode)
            .child(el().size(120.0, 40.0).shape(shape))
            .child(text("Toggle me").pin(Some(40.0), Some(60.0), None, None))
    }

    let zoom = Live::new(1.0);
    let mut rt = Runtime::new(State { mode: ScreenScale::NONE, zoom: zoom.clone() }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // Flip zoom to 0.5x and toggle mode across commits; compare against a fresh Runtime each time.
    zoom.set(0.5);
    rt.frame(0.016);
    for mode in [ScreenScale::ALL, ScreenScale::STROKES, ScreenScale::TEXT, ScreenScale::NONE] {
        rt.state.mode = mode;
        rt.core_mut().commit.dirty = true;
        rt.frame(0.25);
        rt.frame(0.25);

        let mut fresh = Runtime::new(
            State { mode, zoom: Live::new(0.5) },
            view,
            (300.0, 200.0),
            Env::new(true, 1.0),
        );
        fresh.frame(0.0);
        fresh.frame(0.25);
        assert_instances_identical(
            &normalize_glyph_atlas_origin(&rt.core().instances),
            &normalize_glyph_atlas_origin(&fresh.core().instances),
            &format!("toggled mode={mode:?} vs fresh runtime"),
        );
    }
}
