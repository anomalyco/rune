//! Deterministic unit tests for `ScreenScale` inheritance and overrides in
//! `Runtime::paint_at_scale` and `Runtime::paint_subtree_at_scale`.

use super::tests::{assert_crisp_grayscale_glyph, font_px, glyphs_of, instance_bytes};
use crate::render::{Instance, Kind};
use crate::text::FontSmoothing;
use crate::{Color, Cx, El, Env, Runtime, Shape, el, text};

#[test]
fn paint_at_scale_propagates_screen_scale_inheritance_and_overrides() {
    use crate::{LineCap, Live, ScaleMode, ScreenScale};

    fn scene(z: &Live<f32>, _: &mut Cx<Live<f32>>) -> El {
        let line_shape = Shape::new().line([0.0, 4.0], [100.0, 4.0], 2.0, LineCap::Butt, Color::WHITE);
        let rich_shape = Shape::new()
            .line([0.0, 10.0], [100.0, 10.0], 2.0, LineCap::Butt, Color::WHITE)
            .rounded_rect([0.0, 20.0, 80.0, 40.0], 12.0, Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 });
        el().size(400.0, 300.0)
            .origin(0.0, 0.0)
            .live_scale_screen(z, ScreenScale::ALL)
            .child(
                // Nested static scale(0.5) => effective user zoom 0.25 with inherited ScreenScale::ALL.
                el().absolute(0.0, 0.0)
                    .size(400.0, 300.0)
                    .origin(0.0, 0.0)
                    .scale(0.5)
                    .child(
                        el().absolute(10.0, 10.0)
                            .size(100.0, 80.0)
                            .radius(16.0)
                            .fill(Color { r: 0.1, g: 0.2, b: 0.3, a: 1.0 })
                            .border(2.0, Color::WHITE)
                            .outline(2.0, 3.0, Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 })
                            .mark(1),
                    )
                    .child(
                        el().absolute(130.0, 10.0)
                            .size(100.0, 80.0)
                            .border(1.0, Color::WHITE)
                            .border_dash(6.0, 4.0)
                            .border_dash_phase(2.0)
                            .mark(2),
                    )
                    .child(
                        el().absolute(10.0, 110.0)
                            .size(100.0, 80.0)
                            .border_sides([1.0, 2.0, 3.0, 4.0], Color::WHITE)
                            .mark(3),
                    )
                    .child(
                        el().absolute(130.0, 110.0)
                            .size(100.0, 80.0)
                            .shape(rich_shape)
                            .mark(4),
                    )
                    .child(
                        el().absolute(130.0, 200.0)
                            .size(100.0, 20.0)
                            .non_scaling_strokes(false)
                            .shape(line_shape.clone())
                            .mark(5),
                    )
                    .child(
                        text("Map label")
                            .font(font_px(14.0))
                            .color(Color::WHITE)
                            .origin(0.0, 0.0)
                            .absolute(250.0, 40.0)
                            .mark(6),
                    )
                    .child(
                        text("Map label")
                            .font(font_px(14.0))
                            .color(Color::WHITE)
                            .screen_text(false)
                            .origin(0.0, 0.0)
                            .absolute(250.0, 90.0)
                            .mark(7),
                    )
                    .child(
                        el().absolute(0.0, 0.0)
                            .size(400.0, 300.0)
                            .scale_mode(ScaleMode::Layer)
                            .child(
                                el().absolute(130.0, 230.0)
                                    .size(100.0, 20.0)
                                    .shape(line_shape.clone())
                                    .mark(8),
                            )
                            .child(
                                text("Map label")
                                    .font(font_px(14.0))
                                    .color(Color::WHITE)
                                    .origin(0.0, 0.0)
                                    .absolute(250.0, 140.0)
                                    .mark(9),
                            ),
                    ),
            )
            .child(
                // Reset to Layer then opt back in per element under user zoom 0.25.
                el().absolute(0.0, 0.0)
                    .size(400.0, 300.0)
                    .origin(0.0, 0.0)
                    .scale_mode(ScaleMode::Layer)
                    .scale(0.5)
                    .child(
                        el().absolute(130.0, 260.0)
                            .size(100.0, 20.0)
                            .non_scaling_strokes(true)
                            .shape(line_shape)
                            .mark(10),
                    )
                    .child(
                        text("Map label")
                            .font(font_px(14.0))
                            .color(Color::WHITE)
                            .screen_text(true)
                            .origin(0.0, 0.0)
                            .absolute(250.0, 190.0)
                            .mark(11),
                    ),
            )
    }

    fn marked<'a>(insts: &'a [Instance], marks: &[u32], m: u32) -> Vec<&'a Instance> {
        insts.iter().zip(marks).filter(|(_, mk)| **mk == m).map(|(i, _)| i).collect()
    }
    let max_glyph_h = |insts: &[&Instance]| -> f32 {
        insts
            .iter()
            .filter(|i| i.kind() == Some(Kind::Glyph) && i.rect[3] > 0.0)
            .map(|g| g.rect[3])
            .fold(0.0_f32, f32::max)
    };

    for (env_scale, target_scale) in [(1.0_f32, 3.0_f32), (2.0_f32, 3.0_f32)] {
        let mut rt = Runtime::new(Live::new(0.5), scene, (400.0, 300.0), Env::new(true, env_scale));
        rt.track_marks = true;
        rt.set_font_smoothing(FontSmoothing::Off);
        rt.frame(0.0);
        let live_before = instance_bytes(&rt.instances);

        let mut rt_ref = Runtime::new(Live::new(0.5), scene, (400.0, 300.0), Env::new(true, target_scale));
        rt_ref.track_marks = true;
        rt_ref.set_font_smoothing(FontSmoothing::Off);
        rt_ref.frame(0.0);

        let scaled = rt.paint_at_scale(target_scale).expect("scaled paint with ScreenScale");
        let ctx = format!("env={env_scale}->target={target_scale}");

        // Solid box (mark 1): border & outline stay at target DPI while box radius scales by 0.25 * target.
        let m1 = marked(&scaled.instances, &scaled.marks, 1);
        let solid = m1
            .iter()
            .copied()
            .find(|i| i.kind() == Some(Kind::Rect) && i.fill[3] > 0.5 && i.border[3] > 0.5)
            .expect("solid bordered box");
        assert!((solid.params[0] - 2.0 * target_scale).abs() <= 1e-4, "{ctx}: border={}", solid.params[0]);
        assert!((solid.radii[0] - 16.0 * 0.25 * target_scale).abs() <= 1e-3, "{ctx}: radius={}", solid.radii[0]);
        let outline = m1
            .iter()
            .copied()
            .find(|i| i.kind() == Some(Kind::Rect) && i.fill == [0.0; 4] && i.border[0] > 0.9)
            .expect("outline");
        assert!((outline.params[0] - 2.0 * target_scale).abs() <= 1e-4, "{ctx}: outline_w={}", outline.params[0]);
        assert!(((outline.rect[2] - solid.rect[2]) - 10.0 * target_scale).abs() <= 0.15, "{ctx}: outline expand");

        // Dashed border (mark 2): width 1 * target, uv [6, 4, 2, 0] * target.
        let dashed = marked(&scaled.instances, &scaled.marks, 2)
            .into_iter()
            .find(|i| i.kind() == Some(Kind::Dashed))
            .expect("dashed border");
        assert!((dashed.params[0] - target_scale).abs() <= 1e-4, "{ctx}: dashed w={}", dashed.params[0]);
        assert!((dashed.uv[0] - 6.0 * target_scale).abs() <= 1e-4);
        assert!((dashed.uv[1] - 4.0 * target_scale).abs() <= 1e-4);
        assert!((dashed.uv[2] - 2.0 * target_scale).abs() <= 1e-4);

        // Per-side border widths (mark 3): [1, 2, 3, 4] * target.
        let sides = marked(&scaled.instances, &scaled.marks, 3)
            .into_iter()
            .find(|i| i.kind() == Some(Kind::Rect) && i.fill == [0.0; 4] && i.uv[3] > 0.5)
            .expect("border_sides");
        for (a, exp) in sides.uv.iter().zip([1.0_f32, 2.0, 3.0, 4.0]) {
            assert!((*a - exp * target_scale).abs() <= 1e-4, "{ctx}: side={a}, exp={}", exp * target_scale);
        }

        // Inherited shape stroke (mark 4): stroke width 2 * target; length & shape rect radius scale by 0.25 * target.
        let m4 = marked(&scaled.instances, &scaled.marks, 4);
        let seg4 = m4.iter().copied().find(|i| i.kind() == Some(Kind::Segment)).expect("inherited segment");
        assert!((seg4.params[0] * 2.0 - 2.0 * target_scale).abs() <= 1e-4, "{ctx}: seg4 w={}", seg4.params[0] * 2.0);
        assert!(((seg4.radii[2] - seg4.radii[0]) - 100.0 * 0.25 * target_scale).abs() <= 0.15);
        let rect4 = m4
            .iter()
            .copied()
            .find(|i| i.kind() == Some(Kind::Rect) && i.fill[2] > 0.9)
            .expect("shape rounded_rect");
        assert!((rect4.radii[0] - 12.0 * 0.25 * target_scale).abs() <= 1e-3);
        assert!((rect4.rect[2] - 80.0 * 0.25 * target_scale).abs() <= 0.15);

        // Opt-out (mark 5) and ScaleMode::Layer reset (mark 8) scale stroke width by 0.25 * target.
        for m in [5u32, 8] {
            let seg = marked(&scaled.instances, &scaled.marks, m)
                .into_iter()
                .find(|i| i.kind() == Some(Kind::Segment))
                .expect("scaled segment");
            assert!(
                (seg.params[0] * 2.0 - 2.0 * 0.25 * target_scale).abs() <= 1e-4,
                "{ctx}: mark {m} stroke width must scale with zoom, got {}",
                seg.params[0] * 2.0
            );
        }

        // Per-element opt-in under ScaleMode::Layer (mark 10): stroke width stays 2 * target.
        let seg10 = marked(&scaled.instances, &scaled.marks, 10)
            .into_iter()
            .find(|i| i.kind() == Some(Kind::Segment))
            .expect("opt-in segment");
        assert!((seg10.params[0] * 2.0 - 2.0 * target_scale).abs() <= 1e-4, "{ctx}: seg10 w={}", seg10.params[0] * 2.0);

        // Screen-unit text (marks 6, 11) matches native target_scale 1x glyphs; opt-out/layer (marks 7, 9) scale by 0.25x.
        let ref_screen_h = max_glyph_h(&marked(&rt_ref.instances, &rt_ref.marks, 6));
        let ref_scaled_h = max_glyph_h(&marked(&rt_ref.instances, &rt_ref.marks, 7));
        assert!(ref_screen_h >= 20.0 && ref_scaled_h < ref_screen_h * 0.45);
        for m in [6u32, 11] {
            let glyphs: Vec<_> = marked(&scaled.instances, &scaled.marks, m)
                .into_iter()
                .filter(|i| i.kind() == Some(Kind::Glyph) && i.rect[3] > 0.0)
                .collect();
            assert!(!glyphs.is_empty(), "{ctx}: mark {m} must emit glyphs");
            for g in &glyphs {
                assert_crisp_grayscale_glyph(g, &format!("{ctx} mark={m}"));
            }
            let h = max_glyph_h(&glyphs);
            assert!(
                (h - ref_screen_h).abs() <= 2.0,
                "{ctx}: screen_text mark {m} height ({h}) must match native {target_scale}x ({ref_screen_h})"
            );
        }
        for m in [7u32, 9] {
            let h = max_glyph_h(&marked(&scaled.instances, &scaled.marks, m));
            assert!(
                h > 0.0 && h < ref_screen_h * 0.45 && (h - ref_scaled_h).abs() <= 2.0,
                "{ctx}: scaled text mark {m} height ({h}) must match 0.25x native ({ref_scaled_h}, screen={ref_screen_h})"
            );
        }

        assert_eq!(rt.env.scale, env_scale);
        assert_eq!(instance_bytes(&rt.instances), live_before);
    }
}

#[test]
fn paint_subtree_at_scale_preserves_inherited_screen_scale_from_zoomed_ancestor() {
    use crate::{LineCap, Live, ScreenScale};

    fn scene(z: &Live<f32>, _: &mut Cx<Live<f32>>) -> El {
        let line = Shape::new().line([0.0, 4.0], [80.0, 4.0], 2.0, LineCap::Butt, Color::WHITE);
        el().size(300.0, 200.0)
            .origin(0.0, 0.0)
            .live_scale_screen(z, ScreenScale::ALL)
            .child(
                el().key("card")
                    .absolute(40.0, 20.0)
                    .size(120.0, 80.0)
                    .fill(Color { r: 0.1, g: 0.2, b: 0.3, a: 1.0 })
                    .border(2.0, Color::WHITE)
                    .mark(1)
                    .child(
                        el().absolute(10.0, 10.0)
                            .size(80.0, 10.0)
                            .shape(line)
                            .mark(2),
                    )
                    .child(
                        text("Tag")
                            .key("tag")
                            .font(font_px(14.0))
                            .color(Color::WHITE)
                            .origin(0.0, 0.0)
                            .absolute(10.0, 25.0)
                            .mark(3),
                    )
                    .child(
                        text("Tag")
                            .font(font_px(14.0))
                            .color(Color::WHITE)
                            .screen_text(false)
                            .origin(0.0, 0.0)
                            .absolute(10.0, 55.0)
                            .mark(4),
                    ),
            )
    }

    let mut rt = Runtime::new(Live::new(0.5), scene, (300.0, 200.0), Env::new(true, 1.0));
    rt.track_marks = true;
    rt.set_font_smoothing(FontSmoothing::Off);
    rt.frame(0.0);

    let mut rt_ref = Runtime::new(Live::new(0.5), scene, (300.0, 200.0), Env::new(true, 3.0));
    rt_ref.track_marks = true;
    rt_ref.set_font_smoothing(FontSmoothing::Off);
    rt_ref.frame(0.0);

    let sub = rt.paint_subtree_at_scale("card", 3.0).expect("3x subtree under zoomed ScreenScale ancestor");
    assert_eq!(sub.size, (180, 120), "card geometry scales by 0.5 zoom * 3.0 DPI");

    // Card border inherits non_scaling_strokes from zoomed ancestor => 2.0 * 3.0 = 6.0 px.
    let card_rect = sub
        .instances
        .iter()
        .zip(&sub.marks)
        .find(|(i, m)| **m == 1 && i.kind() == Some(Kind::Rect))
        .map(|(i, _)| i)
        .expect("card rect");
    assert!((card_rect.params[0] - 6.0).abs() <= 1e-4, "card border={}", card_rect.params[0]);

    // Child shape segment inherits non_scaling_strokes => width 6.0 px, length 80 * 0.5 * 3 = 120 px.
    let seg = sub
        .instances
        .iter()
        .zip(&sub.marks)
        .find(|(i, m)| **m == 2 && i.kind() == Some(Kind::Segment))
        .map(|(i, _)| i)
        .expect("child segment");
    assert!((seg.params[0] * 2.0 - 6.0).abs() <= 1e-4, "seg width={}", seg.params[0] * 2.0);
    assert!(((seg.radii[2] - seg.radii[0]) - 120.0).abs() <= 0.15);

    // Inherited screen_text (mark 3) matches native 3x 1x-text height; opted-out (mark 4) is ~half height.
    let glyph_h = |insts: &[Instance], marks: &[u32], m: u32| -> f32 {
        insts
            .iter()
            .zip(marks)
            .filter(|(i, mk)| **mk == m && i.kind() == Some(Kind::Glyph) && i.rect[3] > 0.0)
            .map(|(g, _)| g.rect[3])
            .fold(0.0_f32, f32::max)
    };
    let ref_tag_h = glyph_h(&rt_ref.instances, &rt_ref.marks, 3);
    let sub_tag_h = glyph_h(&sub.instances, &sub.marks, 3);
    let sub_tiny_h = glyph_h(&sub.instances, &sub.marks, 4);
    assert!(
        (sub_tag_h - ref_tag_h).abs() <= 2.0,
        "inherited screen_text in subtree ({sub_tag_h}) must match native 3x ({ref_tag_h})"
    );
    assert!(
        sub_tiny_h > 0.0 && sub_tag_h > sub_tiny_h * 1.5,
        "screen_text ({sub_tag_h}) must stay unscaled relative to opted-out 0.5x text ({sub_tiny_h})"
    );

    // Capturing the screen_text element itself as subtree root keeps 1x @ 3x target size & glyphs.
    let tag_sub = rt.paint_subtree_at_scale("tag", 3.0).expect("3x screen_text root subtree");
    let tag_h = glyphs_of(&tag_sub.instances).iter().map(|g| g.rect[3]).fold(0.0_f32, f32::max);
    assert!(
        (tag_h - ref_tag_h).abs() <= 2.0,
        "screen_text root subtree glyphs ({tag_h}) must match native 3x ({ref_tag_h})"
    );
}
