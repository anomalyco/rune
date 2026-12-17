use std::f32::consts::{FRAC_PI_2, TAU};

use rune::render::{KIND_GLYPH, KIND_SEGMENT, KIND_TRIANGLE};
use rune::shape::Op;
use rune::{Color, Cx, El, Env, LineCap, Runtime, col, row};

use super::{ProgressCircle, progress_circle_shape};
use crate::Kit;

fn assert_near(actual: f32, expected: f32, eps: f32, label: &str) {
    assert!(
        (actual - expected).abs() <= eps,
        "{label}: expected {expected}, got {actual} (diff {})",
        (actual - expected).abs()
    );
}

fn assert_rgba_near(actual: [f32; 4], expected: [f32; 4], label: &str) {
    for i in 0..4 {
        assert_near(actual[i], expected[i], 1e-4, &format!("{label}[{i}]"));
    }
}

fn expected_point(size: f32, radius: f32, fraction: f32) -> [f32; 2] {
    let center = size * 0.5;
    let angle = -FRAC_PI_2 + fraction * TAU;
    let (sin, cos) = angle.sin_cos();
    [center + radius * cos, center + radius * sin]
}

#[test]
fn progress_circle_shape_is_continuous_not_quantized() {
    let ink = Color { r: 0.2, g: 0.6, b: 0.9, a: 1.0 };
    let track = ink.alpha(0.2);

    let shape_61 = progress_circle_shape(48.0, None, 0.61, ink, track);
    let shape_62 = progress_circle_shape(48.0, None, 0.62, ink, track);

    assert_eq!(shape_61.ops.len(), 2);
    assert_eq!(shape_62.ops.len(), 2);

    let end_61 = match &shape_61.ops[1] {
        Op::Stroke { points, closed, width, cap, color } => {
            assert!(!closed);
            assert_near(*width, 6.0, 1e-5, "default 48pt stroke width");
            assert_eq!(*cap, LineCap::Round);
            assert_eq!(*color, ink);
            assert_near(points[0][0], 24.0, 1e-4, "start x at 12 o'clock");
            assert_near(points[0][1], 6.0, 1e-4, "start y at 12 o'clock");
            *points.last().expect("arc end point")
        }
        other => panic!("expected arc Op::Stroke, got {other:?}"),
    };
    let end_62 = match &shape_62.ops[1] {
        Op::Stroke { points, closed, .. } => {
            assert!(!closed);
            *points.last().expect("arc end point")
        }
        other => panic!("expected arc Op::Stroke, got {other:?}"),
    };

    let want_61 = expected_point(48.0, 18.0, 0.61);
    let want_62 = expected_point(48.0, 18.0, 0.62);
    assert_near(end_61[0], want_61[0], 1e-4, "61% end x");
    assert_near(end_61[1], want_61[1], 1e-4, "61% end y");
    assert_near(end_62[0], want_62[0], 1e-4, "62% end x");
    assert_near(end_62[1], want_62[1], 1e-4, "62% end y");

    let sep = ((end_61[0] - end_62[0]).powi(2) + (end_61[1] - end_62[1]).powi(2)).sqrt();
    assert!(sep > 1.0, "0.61 and 0.62 endpoints must be distinct (sep={sep})");
}

#[test]
fn progress_circle_bounds_and_invalid_inputs_are_safe() {
    let ink = Color::WHITE;
    let track = Color::WHITE.alpha(0.2);

    // 0.0, negative, and NaN render only the closed track ring (no indicator arc).
    for v in [0.0, -0.25, f32::NEG_INFINITY, f32::NAN] {
        let sh = progress_circle_shape(16.0, None, v, ink, track);
        assert_eq!(sh.ops.len(), 1, "value={v:?}: track only");
        match &sh.ops[0] {
            Op::Stroke { closed, width, cap, color, points } => {
                assert!(*closed);
                assert_near(*width, 2.0, 1e-5, "default 16pt stroke");
                assert_eq!(*cap, LineCap::Round);
                assert_eq!(*color, track);
                for &[x, y] in points {
                    assert!(x.is_finite() && y.is_finite());
                    let r = ((x - 8.0).powi(2) + (y - 8.0).powi(2)).sqrt();
                    assert_near(r, 6.0, 1e-4, "default 16pt radius");
                }
            }
            other => panic!("expected track Op::Stroke, got {other:?}"),
        }
    }

    // 1.0 and values > 1.0 emit a seamless closed circle for the indicator arc.
    for v in [1.0, 1.5, f32::INFINITY] {
        let sh = progress_circle_shape(16.0, None, v, ink, track);
        assert_eq!(sh.ops.len(), 2, "value={v:?}: track + closed indicator");
        match &sh.ops[1] {
            Op::Stroke { closed, width, cap, color, .. } => {
                assert!(*closed, "value={v:?}: full circle must be closed");
                assert_near(*width, 2.0, 1e-5, "full circle width");
                assert_eq!(*cap, LineCap::Round);
                assert_eq!(*color, ink);
            }
            other => panic!("expected closed indicator Op::Stroke, got {other:?}"),
        }
    }

    // Non-positive or non-finite thickness/size yields an empty shape without panicking.
    for bad in [0.0, -2.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(progress_circle_shape(16.0, Some(bad), 0.5, ink, track).is_empty());
        assert!(progress_circle_shape(bad, None, 0.5, ink, track).is_empty());
    }

    // Oversized thickness clamps to outer radius (size * 7 / 16) so radius stays positive.
    let thick = progress_circle_shape(16.0, Some(40.0), 0.5, ink, track);
    assert_eq!(thick.ops.len(), 2);
    match &thick.ops[1] {
        Op::Stroke { width, points, .. } => {
            assert_near(*width, 7.0, 1e-5, "clamped max thickness");
            for &[x, y] in points {
                let r = ((x - 8.0).powi(2) + (y - 8.0).powi(2)).sqrt();
                assert_near(r, 3.5, 1e-4, "centerline stays inside box");
            }
        }
        other => panic!("expected Op::Stroke, got {other:?}"),
    }

    // Transparent track omits the track op and renders only the indicator arc.
    let no_track = progress_circle_shape(24.0, Some(3.0), 0.5, ink, Color::TRANSPARENT);
    assert_eq!(no_track.ops.len(), 1);
}

#[test]
fn progress_circle_custom_thickness_color_and_track_color_render_without_glyph_icons() {
    let warn = Color { r: 0.95, g: 0.55, b: 0.1, a: 1.0 };
    let warn_track = Color { r: 0.35, g: 0.25, b: 0.2, a: 0.4 };
    let danger = Color { r: 0.9, g: 0.15, b: 0.15, a: 1.0 };
    let danger_track = Color { r: 0.15, g: 0.15, b: 0.2, a: 1.0 };

    struct State {
        warn: Color,
        warn_track: Color,
        danger: Color,
        danger_track: Color,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let k = Kit::neutral(true);
        row()
            .gap(12.0)
            .child(
                ProgressCircle::new(0.61)
                    .size(48.0)
                    .thickness(3.0)
                    .color(s.warn)
                    .track_color(s.warn_track)
                    .label("Quota")
                    .build(&k)
                    .key("warn-ring"),
            )
            .child(
                ProgressCircle::new(0.85)
                    .size(32.0)
                    .thickness(5.0)
                    .color(s.danger)
                    .track_color(s.danger_track)
                    .label("Over limit")
                    .value_text("85 / 100")
                    .build(&k)
                    .key("danger-ring"),
            )
    }

    let mut rt = Runtime::new(
        State { warn, warn_track, danger, danger_track },
        view,
        (160.0, 80.0),
        Env::new(true, 1.0),
    );
    assert!(!rt.frame(0.0));

    // Zero glyph icons means the legacy static icon cache is completely gone.
    assert!(
        rt.instances.iter().all(|i| i.params[1] != KIND_GLYPH),
        "ProgressCircle must draw vector primitives, not static glyph icons"
    );

    let warn_fill = warn.premul_srgb(1.0);
    let warn_track_fill = warn_track.premul_srgb(1.0);
    let danger_fill = danger.premul_srgb(1.0);
    let danger_track_fill = danger_track.premul_srgb(1.0);

    let close_fill = |a: [f32; 4], b: [f32; 4]| {
        (0..4).all(|i| (a[i] - b[i]).abs() < 1e-4)
    };

    let warn_segs: Vec<_> = rt
        .instances
        .iter()
        .filter(|i| i.params[1] == KIND_SEGMENT && close_fill(i.fill, warn_fill))
        .collect();
    assert!(!warn_segs.is_empty(), "opaque warn arc emits KIND_SEGMENT capsules");
    for seg in &warn_segs {
        assert_near(seg.params[0], 1.5, 1e-4, "warn half-width = 3.0 / 2");
        assert_near(seg.params[2], 1.0, 1e-4, "warn round cap flag");
    }

    let warn_track_tris = rt
        .instances
        .iter()
        .filter(|i| i.params[1] == KIND_TRIANGLE && close_fill(i.fill, warn_track_fill))
        .count();
    assert!(
        warn_track_tris > 0,
        "translucent warn track expands to non-overlapping KIND_TRIANGLE ribbon"
    );

    let danger_segs: Vec<_> = rt
        .instances
        .iter()
        .filter(|i| i.params[1] == KIND_SEGMENT && close_fill(i.fill, danger_fill))
        .collect();
    assert!(!danger_segs.is_empty(), "opaque danger arc emits KIND_SEGMENT capsules");
    for seg in &danger_segs {
        assert_near(seg.params[0], 2.5, 1e-4, "danger half-width = 5.0 / 2");
        assert_near(seg.params[2], 1.0, 1e-4, "danger round cap flag");
    }

    let danger_track_segs: Vec<_> = rt
        .instances
        .iter()
        .filter(|i| i.params[1] == KIND_SEGMENT && close_fill(i.fill, danger_track_fill))
        .collect();
    assert!(!danger_track_segs.is_empty(), "opaque danger track emits KIND_SEGMENT capsules");
    for seg in &danger_track_segs {
        assert_near(seg.params[0], 2.5, 1e-4, "danger track half-width = 5.0 / 2");
    }

    // Accessibility attributes remain intact on both rings.
    fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
        if v["key"] == key {
            return Some(v);
        }
        v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
    }

    let tree = rt.accessibility_json();
    let find = |key: &str| find_a11y(&tree, key).expect("ring a11y node");
    let w_node = find("warn-ring");
    assert_eq!(w_node["role"], "progress-indicator");
    assert_eq!(w_node["name"], "Quota");
    assert_eq!(w_node["value"], "61%");
    assert_eq!(w_node["range"], rune::rune_json::json!([0.61, 0.0, 1.0, null]));

    let d_node = find("danger-ring");
    assert_eq!(d_node["role"], "progress-indicator");
    assert_eq!(d_node["name"], "Over limit");
    assert_eq!(d_node["value"], "85 / 100");
    assert_eq!(d_node["range"], rune::rune_json::json!([0.85, 0.0, 1.0, null]));
}

#[test]
fn progress_circle_draws_1000_distinct_values_without_quantization_or_icon_leaks() {
    fn view(value: &f32, _: &mut Cx<f32>) -> El {
        let k = Kit::neutral(true);
        col().child(ProgressCircle::new(*value).size(48.0).build(&k).key("ring"))
    }

    let k = Kit::neutral(true);
    let ink_fill = k.c.icon_muted.premul_srgb(1.0);
    let track_fill = k.c.icon_muted.alpha(k.c.icon_muted.a * 0.2).premul_srgb(1.0);

    let mut rt = Runtime::new(0.0f32, view, (64.0, 64.0), Env::new(true, 1.0));
    assert!(!rt.frame(0.0));
    assert!(rt.instances.iter().all(|i| i.params[1] != KIND_GLYPH));
    assert!(
        rt.instances.iter().all(|i| i.params[1] != KIND_SEGMENT),
        "0.0 draws track only, no indicator segments"
    );
    let track_inst = rt
        .instances
        .iter()
        .find(|i| i.params[1] == KIND_TRIANGLE)
        .expect("default translucent track draws triangles");
    assert_rgba_near(track_inst.fill, track_fill, "default track fill");

    let mut prev_end: Option<[f32; 2]> = None;
    for step in 1..1000 {
        let v = step as f32 / 1000.0;
        rt.update(|s, _| *s = v);
        assert!(!rt.frame(0.0));
        assert!(rt.instances.iter().all(|i| i.params[1] != KIND_GLYPH));

        let last_seg = rt
            .instances
            .iter()
            .rfind(|i| i.params[1] == KIND_SEGMENT)
            .expect("non-zero value emits indicator segments");
        assert_rgba_near(last_seg.fill, ink_fill, "default indicator fill");
        assert_near(last_seg.params[0], 3.0, 1e-4, "default 48pt half-width = 3.0");
        assert_near(last_seg.params[2], 1.0, 1e-4, "round cap");

        let end = [last_seg.radii[2], last_seg.radii[3]];
        let want = expected_point(48.0, 18.0, v);
        assert_near(end[0], want[0], 0.05, "rendered arc endpoint x");
        assert_near(end[1], want[1], 0.05, "rendered arc endpoint y");
        if let Some(prev) = prev_end {
            assert!(
                (end[0] - prev[0]).abs() > 1e-3 || (end[1] - prev[1]).abs() > 1e-3,
                "step {step} must advance continuously past step {}",
                step - 1
            );
        }
        prev_end = Some(end);
    }

    // 1.0 closes back to 12 o'clock.
    rt.update(|s, _| *s = 1.0);
    assert!(!rt.frame(0.0));
    assert!(rt.instances.iter().all(|i| i.params[1] != KIND_GLYPH));
    let segs: Vec<_> = rt.instances.iter().filter(|i| i.params[1] == KIND_SEGMENT).collect();
    assert!(segs.len() >= 32, "1.0 renders full closed ring");
    let first = segs.first().expect("first segment");
    let last = segs.last().expect("last segment");
    assert_near(first.radii[0], 24.0, 0.05, "closed start x");
    assert_near(first.radii[1], 6.0, 0.05, "closed start y");
    assert_near(last.radii[2], first.radii[0], 0.05, "closed end meets start x");
    assert_near(last.radii[3], first.radii[1], 0.05, "closed end meets start y");
}

#[test]
fn progress_circle_default_track_keeps_fixed_0_2_alpha_on_linear_light_kit() {
    for dark in [false, true] {
        let mut kit = rune::theme::with_blend(false, || Kit::neutral(dark));
        kit.blend_over = Some(kit.c.bg_base);

        let ink = kit.c.icon_muted;
        let expected_track = ink.alpha(ink.a * 0.2);
        let blend_adjusted = rune::theme::with_blend(false, || kit.alpha(ink, ink.a * 0.2));
        assert!(
            (blend_adjusted.a - expected_track.a).abs() > 1e-3,
            "dark={dark}: linear-light kit.alpha must differ from fixed 0.2 alpha"
        );

        let custom_ink = Color { r: 0.2, g: 0.6, b: 0.9, a: 0.5 };
        let expected_custom_track = custom_ink.alpha(custom_ink.a * 0.2);

        let mut rt = Runtime::new(
            (kit.clone(), custom_ink),
            |(k, custom): &(Kit, Color), _: &mut Cx<(Kit, Color)>| {
                row()
                    .child(ProgressCircle::new(0.0).size(48.0).build(k).key("default-ink"))
                    .child(
                        ProgressCircle::new(0.0)
                            .size(48.0)
                            .color(*custom)
                            .build(k)
                            .key("custom-ink"),
                    )
            },
            (120.0, 64.0),
            Env::new(dark, 1.0),
        );
        rt.set_srgb_blend(false);
        assert!(!rt.frame(0.0));

        let default_want = expected_track.premul(1.0);
        let blend_wrong = blend_adjusted.premul(1.0);
        let custom_want = expected_custom_track.premul(1.0);
        let close_fill = |a: [f32; 4], b: [f32; 4]| (0..4).all(|i| (a[i] - b[i]).abs() < 1e-4);

        let default_tri = rt
            .instances
            .iter()
            .find(|i| i.params[1] == KIND_TRIANGLE && close_fill(i.fill, default_want))
            .expect("linear-light kit default track must keep fixed 0.2 alpha");
        assert_near(default_tri.fill[3], ink.a * 0.2, 1e-4, "default track alpha");
        assert!(
            !rt.instances
                .iter()
                .any(|i| i.params[1] == KIND_TRIANGLE && close_fill(i.fill, blend_wrong)),
            "dark={dark}: default track must not use blend_over-adjusted kit.alpha"
        );

        let custom_tri = rt
            .instances
            .iter()
            .find(|i| i.params[1] == KIND_TRIANGLE && close_fill(i.fill, custom_want))
            .expect("custom translucent color track must keep exact ink.a * 0.2");
        assert_near(custom_tri.fill[3], custom_ink.a * 0.2, 1e-4, "custom track alpha");
    }
}
