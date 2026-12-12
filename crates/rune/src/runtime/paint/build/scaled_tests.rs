//! Deterministic unit and headless GPU render tests for `Runtime::paint_at_scale`,
//! `Runtime::paint_rect_at_scale`, `Runtime::paint_subtree_at_scale`, `Frame::paint_at_scale`,
//! `Frame::paint_rect_at_scale`, `Frame::draw_ui_at_scale`, `Frame::draw_ui_rect_at_scale`,
//! `Renderer::prepare_scaled`, and `Renderer::draw_scaled_target_range_with`.

use crate::compose::Frame;
use crate::render::{Instance, Kind};
use crate::text::{FontSmoothing, Icon};
use crate::{Color, Cx, El, Env, Runtime, Shape, TextStyle, el, icon, text};

static TEST_SQUARE_ICON: Icon = Icon::svg(
    "test-square",
    r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect x="2" y="2" width="12" height="12" fill="currentColor"/></svg>"#,
);

pub(super) fn font_px(size: f32) -> TextStyle {
    TextStyle::new(size, 400.0)
}

pub(super) fn instance_bytes(list: &[Instance]) -> Vec<u8> {
    bytemuck::cast_slice::<Instance, u8>(list).to_vec()
}

/// Returns every non-empty `KIND_GLYPH` quad in `list`.
///
/// In Rune's glyph encoding (`blend::glyph`), 1:1 rasterized atlas glyphs encode
/// `uv = [atlas_x, atlas_y, 0.0, 0.0]` (`span == 0` = direct unscaled texel load matching
/// `rect[2] x rect[3]`), while stretched/zoomed glyphs carry a non-zero `uv[2..4]`.
pub(super) fn glyphs_of(list: &[Instance]) -> Vec<&Instance> {
    list.iter()
        .filter(|i| i.kind() == Some(Kind::Glyph) && i.rect[2] > 0.0 && i.rect[3] > 0.0)
        .collect()
}

/// Asserts that `g` is a grayscale, 1:1 rasterized glyph (not LCD subpixel and not magnified from
/// a smaller atlas mask).
pub(super) fn assert_crisp_grayscale_glyph(g: &Instance, ctx: &str) {
    let is_outline = g.radii[3] > 0.0;
    if !is_outline {
        assert_eq!(g.radii[0], 0.0, "{ctx}: glyph must use grayscale mask (radii={:?})", g.radii);
        assert_eq!(
            [g.uv[2], g.uv[3]],
            [0.0, 0.0],
            "{ctx}: glyph must load 1:1 from its re-rasterized atlas mask, not magnify a smaller one (rect={:?} uv={:?})",
            g.rect,
            g.uv
        );
    }
}

fn card_text_view(_: &(), _: &mut Cx<()>) -> El {
    el().w_full()
        .h_full()
        .fill(Color { r: 0.1, g: 0.1, b: 0.12, a: 1.0 })
        .child(
            el().key("card")
                .absolute(20.0, 12.0)
                .size(160.0, 64.0)
                .radius(8.0)
                .fill(Color { r: 0.2, g: 0.4, b: 0.9, a: 1.0 })
                .child(
                    text("Hello Rune")
                        .font(font_px(16.0))
                        .color(Color::WHITE),
                ),
        )
}

#[test]
fn rejects_unbuilt_frame_and_invalid_scales() {
    let mut rt = Runtime::new((), card_text_view, (200.0, 100.0), Env::new(true, 1.0));
    assert!(rt.paint_at_scale(2.0).is_err(), "unbuilt runtime must reject paint_at_scale");
    assert!(
        rt.paint_subtree_at_scale("card", 2.0).is_err(),
        "unbuilt runtime must reject paint_subtree_at_scale"
    );

    rt.frame(0.0);

    for bad in [0.0_f32, -0.0, -1.0, -3.5, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(
            rt.paint_at_scale(bad).is_err(),
            "paint_at_scale must reject non-finite or non-positive scale {bad:?}"
        );
        assert!(
            rt.paint_subtree_at_scale("card", bad).is_err(),
            "paint_subtree_at_scale must reject non-finite or non-positive scale {bad:?}"
        );
    }

    assert!(rt.paint_at_scale(1e-5).is_err(), "sub-pixel target must be rejected");
    assert!(rt.paint_at_scale(1000.0).is_err(), "oversized target must be rejected");
    assert!(rt.paint_subtree_at_scale("missing", 2.0).is_err(), "missing key must be rejected");
    assert_eq!(rt.env.scale, 1.0, "rejected calls must not mutate env.scale");
}

#[test]
fn paint_at_scale_rerasterizes_glyphs_and_boxes_at_2x_and_3x_from_1x_window() {
    let mut rt = Runtime::new((), card_text_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let live_bytes_before = instance_bytes(&rt.instances);
    let mut prev_atlas_entries = rt.core().text.atlas.glyph_entries();
    let (live_glyph_count, max_h_1x, sum_w_1x) = {
        let live_glyphs = glyphs_of(&rt.instances);
        assert!(!live_glyphs.is_empty(), "expected non-empty glyphs at 1x");
        (
            live_glyphs.len(),
            live_glyphs.iter().map(|g| g.rect[3]).fold(0.0_f32, f32::max),
            live_glyphs.iter().map(|g| g.rect[2]).sum::<f32>(),
        )
    };
    assert!(max_h_1x >= 6.0, "expected realistic 1x glyph height, got {max_h_1x}");

    for factor in [2.0_f32, 3.0_f32] {
        let scaled = rt.paint_at_scale(factor).expect("paint_at_scale succeeds");
        assert_eq!(scaled.size, ((200.0 * factor) as u32, (100.0 * factor) as u32));
        assert_eq!(scaled.scale, factor);
        assert!(scaled.grayscale_text);

        // Verify new glyph masks were actually rasterized into the shared glyph atlas.
        let atlas_now = rt.core().text.atlas.glyph_entries();
        assert!(
            atlas_now > prev_atlas_entries,
            "expected new {factor}x glyph masks in atlas (before={prev_atlas_entries}, after={atlas_now})"
        );
        prev_atlas_entries = atlas_now;

        // Verify card box rect and corner radius scale cleanly.
        let card_rect = scaled
            .instances
            .iter()
            .find(|i| i.kind() == Some(Kind::Rect) && (i.rect[2] - 160.0 * factor).abs() < 0.5)
            .expect("scaled card rect present");
        assert!((card_rect.rect[0] - 20.0 * factor).abs() < 0.5);
        assert!((card_rect.rect[1] - 12.0 * factor).abs() < 0.5);
        assert!((card_rect.rect[3] - 64.0 * factor).abs() < 0.5);
        assert!((card_rect.radii[0] - 8.0 * factor).abs() < 0.5);

        // Verify glyphs are re-rasterized 1:1 at `factor` (span == 0, grayscale, ~factor x bigger).
        let sg = glyphs_of(&scaled.instances);
        assert_eq!(sg.len(), live_glyph_count, "glyph count unchanged at {factor}x");
        for g in &sg {
            assert_crisp_grayscale_glyph(g, &format!("window@{factor}x"));
        }
        let mut rt_ref = Runtime::new((), card_text_view, (200.0, 100.0), Env::new(true, factor));
        rt_ref.frame(0.0);
        let ref_glyphs = glyphs_of(&rt_ref.instances);
        let ref_max_h = ref_glyphs.iter().map(|g| g.rect[3]).fold(0.0_f32, f32::max);
        let max_h = sg.iter().map(|g| g.rect[3]).fold(0.0_f32, f32::max);
        let sum_w: f32 = sg.iter().map(|g| g.rect[2]).sum();
        assert!(
            max_h > max_h_1x && (max_h - ref_max_h).abs() <= 2.0,
            "glyph height at {factor}x ({max_h}) should match native {factor}x ({ref_max_h}; 1x={max_h_1x})"
        );
        assert!(
            sum_w > sum_w_1x * (factor * 0.7),
            "glyph width sum should grow substantially at {factor}x (1x={sum_w_1x}, {factor}x={sum_w})"
        );
    }

    // Live window runtime state must remain completely uncorrupted.
    assert_eq!(rt.env.scale, 1.0);
    assert_eq!(instance_bytes(&rt.instances), live_bytes_before);

    // Next normal frame at 1.0x must still emit identical 1.0x glyphs.
    rt.frame(0.016);
    assert_eq!(rt.env.scale, 1.0);
    let max_h_after = glyphs_of(&rt.instances).iter().map(|g| g.rect[3]).fold(0.0_f32, f32::max);
    assert_eq!(max_h_after, max_h_1x);
}

#[test]
fn paint_at_scale_2x_window_to_3x_matches_native_3x_glyph_resolution() {
    let mut rt_2x = Runtime::new((), card_text_view, (240.0, 120.0), Env::new(true, 2.0));
    rt_2x.set_font_smoothing(FontSmoothing::Off);
    rt_2x.frame(0.0);

    let mut rt_3x = Runtime::new((), card_text_view, (240.0, 120.0), Env::new(true, 3.0));
    rt_3x.set_font_smoothing(FontSmoothing::Off);
    rt_3x.frame(0.0);

    let scaled = rt_2x.paint_at_scale(3.0).expect("2x -> 3x scaled paint");
    assert_eq!(scaled.size, (720, 360));
    assert_eq!(rt_2x.env.scale, 2.0);

    let sg = glyphs_of(&scaled.instances);
    let ng = glyphs_of(&rt_3x.instances);
    assert!(!sg.is_empty() && sg.len() == ng.len());
    for g in &sg {
        assert_crisp_grayscale_glyph(g, "2x->3x");
    }
    let scaled_h = sg.iter().map(|g| g.rect[3]).fold(0.0_f32, f32::max);
    let native_h = ng.iter().map(|g| g.rect[3]).fold(0.0_f32, f32::max);
    assert!(
        native_h >= 20.0 && (scaled_h - native_h).abs() <= 2.0,
        "2x->3x glyph height ({scaled_h}) should match native 3x ({native_h})"
    );
}

#[test]
fn paint_at_scale_supports_high_still_scale_above_4x() {
    let mut rt = Runtime::new((), card_text_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.set_font_smoothing(FontSmoothing::Off);
    rt.frame(0.0);

    let h_1x = glyphs_of(&rt.instances).iter().map(|g| g.rect[3]).fold(0.0_f32, f32::max);
    assert!(h_1x >= 6.0);
    let scaled_6x = rt.paint_at_scale(6.0).expect("1x -> 6x paint");
    assert_eq!(scaled_6x.size, (1200, 600));
    let sg = glyphs_of(&scaled_6x.instances);
    assert!(!sg.is_empty());
    for g in &sg {
        assert_crisp_grayscale_glyph(g, "1x->6x");
    }
    let h_6x = sg.iter().map(|g| g.rect[3]).fold(0.0_f32, f32::max);
    assert!(
        h_6x >= h_1x * 4.5,
        "6x still scaled paint must rasterize near 6x rather than falling back to 1x (1x={h_1x}, 6x={h_6x})"
    );
}

#[test]
fn paint_at_scale_scales_icons_shapes_and_bypasses_el_cache() {
    fn rich_view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full()
            .h_full()
            .child(
                icon(&TEST_SQUARE_ICON, 16.0)
                    .key("icon")
                    .absolute(8.0, 8.0)
                    .color(Color::WHITE),
            )
            .child(
                el().key("shape")
                    .absolute(40.0, 8.0)
                    .size(24.0, 24.0)
                    .shape(Shape::new().rounded_rect([2.0, 2.0, 20.0, 20.0], 4.0, Color::WHITE)),
            )
            .child(
                el().key("cached")
                    .absolute(8.0, 40.0)
                    .size(120.0, 32.0)
                    .cache()
                    .child(text("Cached").font(font_px(14.0)).color(Color::WHITE)),
            )
    }

    let mut rt = Runtime::new((), rich_view, (160.0, 90.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let live_before = instance_bytes(&rt.instances);
    let atlas_before = rt.core().text.atlas.glyph_entries();

    let scaled = rt.paint_at_scale(3.0).expect("3x rich paint");
    assert_eq!(scaled.size, (480, 270));
    assert!(rt.core().text.atlas.glyph_entries() > atlas_before, "3x icon + text rasterized into atlas");

    // Icon quad sits at (24, 24) with size 48x48 and 1:1 direct texel load (`uv[2..4] == [0, 0]`).
    let icon_quad = scaled
        .instances
        .iter()
        .find(|i| i.kind() == Some(Kind::Glyph) && (i.rect[0] - 24.0).abs() <= 2.0 && i.rect[2] >= 44.0)
        .expect("3x rasterized icon glyph quad present");
    assert!((icon_quad.rect[2] - 48.0).abs() <= 2.0 && (icon_quad.rect[3] - 48.0).abs() <= 2.0);
    assert_crisp_grayscale_glyph(icon_quad, "icon@3x");

    // Shape rounded_rect [2, 2, 20, 20] inside box at (40, 8) scales to [126, 30, 60, 60] r=12.
    let shape_rect = scaled
        .instances
        .iter()
        .find(|i| i.kind() == Some(Kind::Rect) && (i.rect[2] - 60.0).abs() <= 1.0 && (i.rect[3] - 60.0).abs() <= 1.0)
        .expect("3x scaled vector shape rect present");
    assert!((shape_rect.radii[0] - 12.0).abs() <= 0.5, "shape corner radius must scale 3x: {:?}", shape_rect.radii);

    // Cached subtree bypassed its 1x cache and emitted crisp 1:1 3x glyphs.
    let cached_text_glyphs: Vec<_> = scaled
        .instances
        .iter()
        .filter(|i| i.kind() == Some(Kind::Glyph) && i.rect[1] >= 110.0 && i.rect[3] > 0.0)
        .collect();
    assert!(!cached_text_glyphs.is_empty(), "cached subtree text must re-emit glyphs at 3x");
    for g in &cached_text_glyphs {
        assert_crisp_grayscale_glyph(g, "cached@3x");
    }
    let max_cached_h = cached_text_glyphs.iter().map(|g| g.rect[3]).fold(0.0_f32, f32::max);
    assert!(max_cached_h >= 24.0, "cached text must rasterize at 3x (h={max_cached_h})");

    assert_eq!(instance_bytes(&rt.instances), live_before);
}

#[test]
fn paint_at_scale_forces_grayscale_text_and_restores_subpixel_smoothing() {
    for mode in [FontSmoothing::WindfoilRgb, FontSmoothing::ClearType] {
        let mut rt = Runtime::new((), card_text_view, (200.0, 100.0), Env::new(true, 1.0));
        rt.set_font_smoothing(mode);
        rt.frame(0.0);

        // Simulate active dual-source LCD atlas state so both the same-scale and 2x paths are exercised.
        rt.core_mut().text.atlas.lcd = true;
        rt.core_mut().text.atlas.lcd_wanted = true;

        for target_scale in [1.0_f32, 2.0_f32] {
            let scaled = rt.paint_at_scale(target_scale).expect("scaled paint with subpixel window");
            assert!(scaled.grayscale_text);
            let sg = glyphs_of(&scaled.instances);
            assert!(!sg.is_empty(), "mode={mode:?} scale={target_scale}: expected glyphs");
            for g in sg {
                assert_crisp_grayscale_glyph(g, &format!("{mode:?}@{target_scale}x"));
            }
            assert_eq!(rt.font_smoothing(), mode, "requested FontSmoothing must be restored");
            assert!(rt.core().text.atlas.lcd, "atlas.lcd must be restored");
            assert!(rt.core().text.atlas.lcd_wanted, "atlas.lcd_wanted must be restored");
        }
    }
}

#[test]
fn paint_at_scale_same_scale_grayscale_fast_path_matches_live() {
    let mut rt = Runtime::new((), card_text_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.set_font_smoothing(FontSmoothing::Off);
    rt.track_marks = true;
    rt.frame(0.0);

    let atlas_before = rt.core().text.atlas.glyph_entries();
    let same = rt.paint_at_scale(1.0).expect("1x fast path");
    assert_eq!(rt.core().text.atlas.glyph_entries(), atlas_before, "same-scale grayscale fast path must not rasterize");
    assert_eq!(same.size, (200, 100));
    assert_eq!(same.scale, 1.0);
    assert!(same.grayscale_text);
    assert_eq!(instance_bytes(&same.instances), instance_bytes(&rt.instances));
    assert_eq!(same.marks, rt.marks);
}

#[test]
fn paint_at_scale_preserves_marks_effect_slots_and_anchored_overlays() {
    fn scene(_: &(), _: &mut Cx<()>) -> El {
        el().w_full()
            .h_full()
            .child(
                el().key("anchor")
                    .absolute(20.0, 20.0)
                    .size(40.0, 20.0)
                    .mark(7)
                    .fill(Color { r: 0.2, g: 0.6, b: 0.3, a: 1.0 }),
            )
            .child(
                el().key("fx")
                    .absolute(80.0, 10.0)
                    .size(30.0, 15.0)
                    .effect(42),
            )
            .child(
                el().key("tip")
                    .anchored("anchor", crate::Side::Bottom, crate::Align::Start, 4.0)
                    .size(50.0, 12.0)
                    .mark(9)
                    .fill(Color::WHITE),
            )
    }

    let mut rt = Runtime::new((), scene, (200.0, 120.0), Env::new(true, 1.0));
    rt.track_marks = true;
    rt.frame(0.0);

    let live_marks = rt.marks.clone();
    let live_fx = rt.effect_slot(42).expect("live effect slot").scale;
    assert_eq!(live_fx, 1.0);

    let scaled = rt.paint_at_scale(3.0).expect("3x paint with marks, effect, anchor");
    assert_eq!(scaled.marks.len(), scaled.instances.len());
    assert!(scaled.marks.contains(&7), "anchor mark 7 preserved");
    assert!(scaled.marks.contains(&9), "anchored overlay mark 9 preserved");

    let fx = scaled.effect_slot(42).expect("scaled effect slot");
    assert_eq!(fx.scale, 3.0);
    assert!((fx.rect[0] - 240.0).abs() < 0.5);
    assert!((fx.rect[1] - 30.0).abs() < 0.5);
    assert!((fx.rect[2] - 90.0).abs() < 0.5);
    assert!((fx.rect[3] - 45.0).abs() < 0.5);

    // Anchored overlay placed below anchor: anchor bottom = (20 + 20) * 3 = 120, gap = 4 * 3 = 12 -> y = 132.
    let tip = scaled
        .instances
        .iter()
        .zip(&scaled.marks)
        .find(|(inst, m)| **m == 9 && inst.kind() == Some(Kind::Rect))
        .map(|(inst, _)| inst)
        .expect("scaled anchored overlay rect present");
    assert!((tip.rect[0] - 60.0).abs() <= 1.0, "tip x={}", tip.rect[0]);
    assert!((tip.rect[1] - 132.0).abs() <= 1.0, "tip y={}", tip.rect[1]);
    assert!((tip.rect[2] - 150.0).abs() <= 1.0, "tip w={}", tip.rect[2]);
    assert!((tip.rect[3] - 36.0).abs() <= 1.0, "tip h={}", tip.rect[3]);

    assert_eq!(rt.marks, live_marks);
    assert_eq!(rt.effect_slot(42).unwrap().scale, 1.0);
}

#[test]
fn paint_subtree_at_scale_isolates_and_translates_to_origin() {
    fn layered_view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full()
            .h_full()
            .fill(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 })
            .child(
                el().key("card")
                    .absolute(50.0, 30.0)
                    .size(60.0, 40.0)
                    .fill(Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 })
                    .child(text("Hi").font(font_px(14.0)).color(Color::WHITE)),
            )
            .child(
                el().key("occluder")
                    .absolute(45.0, 25.0)
                    .size(70.0, 50.0)
                    .fill(Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 }),
            )
    }

    let mut rt = Runtime::new((), layered_view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let live_before = instance_bytes(&rt.instances);
    let h_1x = glyphs_of(&rt.instances).iter().map(|g| g.rect[3]).fold(0.0_f32, f32::max);
    assert!(h_1x >= 6.0);

    let sub = rt.paint_subtree_at_scale("card", 3.0).expect("3x subtree paint");
    assert_eq!(sub.size, (180, 120));
    assert_eq!(sub.scale, 3.0);
    assert!(sub.grayscale_text);

    // Card rect translated to (0, 0) with exact 3x dimensions.
    let card = sub
        .instances
        .iter()
        .find(|i| i.kind() == Some(Kind::Rect))
        .expect("subtree card rect");
    assert_eq!(card.rect, [0.0, 0.0, 180.0, 120.0]);
    assert!(card.fill[2] > 0.9 && card.fill[0] < 0.05 && card.fill[1] < 0.05);

    // Neither red background nor green occluder may appear in subtree instances.
    assert!(
        sub.instances.iter().all(|i| !(i.kind() == Some(Kind::Rect) && (i.fill[0] > 0.5 || i.fill[1] > 0.5))),
        "surrounding siblings leaked into subtree paint"
    );

    let sg = glyphs_of(&sub.instances);
    assert!(!sg.is_empty());
    for g in &sg {
        assert_crisp_grayscale_glyph(g, "subtree@3x");
    }
    let mut rt_ref = Runtime::new((), layered_view, (200.0, 120.0), Env::new(true, 3.0));
    rt_ref.frame(0.0);
    let ref_h_3x = glyphs_of(&rt_ref.instances).iter().map(|g| g.rect[3]).fold(0.0_f32, f32::max);
    let h_3x = sg.iter().map(|g| g.rect[3]).fold(0.0_f32, f32::max);
    assert!(
        h_3x > h_1x * 2.0 && (h_3x - ref_h_3x).abs() <= 2.0,
        "subtree glyphs must match native 3x rasterization (1x={h_1x}, 3x={h_3x}, native_3x={ref_h_3x})"
    );

    assert_eq!(rt.env.scale, 1.0);
    assert_eq!(instance_bytes(&rt.instances), live_before);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn frame_draw_ui_at_scale_renders_3x_offscreen_and_1x_window_on_same_encoder() {
    use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};

    let Some(gpu) = Gpu::test_headless_or_noop() else { return };

    fn ui(_: &(), _: &mut Cx<()>) -> El {
        el().w_full()
            .h_full()
            .fill(Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 })
            .child(
                el().absolute(10.0, 10.0)
                    .size(60.0, 20.0)
                    .fill(Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 })
                    .child(text("Hi").font(font_px(12.0)).color(Color::WHITE)),
            )
    }

    let mut rt = Runtime::new((), ui, (80.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let win_target = Offscreen::new(&gpu.device, 80, 40);
    let plane_target = Offscreen::new(&gpu.device, 240, 120);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());

    {
        let mut frame = Frame {
            device: &gpu.device,
            queue: &gpu.queue,
            encoder: &mut encoder,
            target: &win_target.view,
            format: OFFSCREEN_FORMAT,
            size: (80, 40),
            dt: 0.0,
            update_ms: 0.0,
            rt: &mut rt,
            ui: &mut renderer,
        };
        let drawn_size = frame
            .draw_ui_at_scale(
                &plane_target.view,
                OFFSCREEN_FORMAT,
                wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                3.0,
            )
            .expect("draw_ui_at_scale 3x");
        assert_eq!(drawn_size, (240, 120));
        // Now draw the 1x window target on the very same CommandEncoder.
        frame.draw_ui();
    }

    plane_target.copy(&mut encoder);
    win_target.copy(&mut encoder);
    let _submission = renderer.submit(&gpu.queue, encoder);

    let plane_rgba = plane_target.read(&gpu.device);
    let win_rgba = win_target.read(&gpu.device);

    let px = |buf: &[u8], w: u32, x: u32, y: u32| -> [u8; 4] {
        let i = ((y * w + x) * 4) as usize;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    };

    // 3x plane target: box spans [30..210, 30..90]. Outside is black; inside right half is pure blue.
    assert_eq!(px(&plane_rgba, 240, 10, 10), [0, 0, 0, 255]);
    assert_eq!(px(&plane_rgba, 240, 180, 60), [0, 0, 255, 255]);
    assert_eq!(px(&plane_rgba, 240, 225, 60), [0, 0, 0, 255]);

    // Verify white glyph pixels actually rendered inside the 3x plane target's text region.
    let plane_slice = plane_rgba.as_slice();
    let bright_3x = (30..150)
        .flat_map(|x| (30..90).map(move |y| px(plane_slice, 240, x, y)))
        .filter(|p| p[0] > 180 && p[1] > 180)
        .count();
    assert!(bright_3x > 20, "expected crisp white text pixels in 3x plane texture, got {bright_3x}");

    // 1x window target: box spans [10..70, 10..30], unaffected by the preceding 3x draw!
    assert_eq!(px(&win_rgba, 80, 4, 4), [0, 0, 0, 255]);
    assert_eq!(px(&win_rgba, 80, 60, 20), [0, 0, 255, 255]);
    assert_eq!(px(&win_rgba, 80, 75, 20), [0, 0, 0, 255]);

    // 3x text must cover roughly ~9x the bright pixel area of 1x text (definitely > 4x).
    let win_slice = win_rgba.as_slice();
    let bright_1x = (10..50)
        .flat_map(|x| (10..30).map(move |y| px(win_slice, 80, x, y)))
        .filter(|p| p[0] > 180 && p[1] > 180)
        .count();
    assert!(
        bright_1x > 0 && bright_3x > bright_1x * 4,
        "expected 3x text pixel coverage ({bright_3x}) >> 1x ({bright_1x})"
    );
    assert_eq!(rt.env.scale, 1.0);
}

#[test]
fn paint_rect_at_scale_rejects_unbuilt_invalid_rects_and_oversized_targets() {
    let mut rt = Runtime::new((), card_text_view, (1440.0, 900.0), Env::new(true, 1.0));
    assert!(
        rt.paint_rect_at_scale([0.0, 0.0, 240.0, 135.0], 2.0).is_err(),
        "unbuilt runtime must reject paint_rect_at_scale"
    );

    rt.frame(0.0);

    for bad_scale in [0.0_f32, -0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(
            rt.paint_rect_at_scale([0.0, 0.0, 240.0, 135.0], bad_scale).is_err(),
            "paint_rect_at_scale must reject scale {bad_scale:?}"
        );
    }

    for bad_rect in [
        [f32::NAN, 0.0, 100.0, 100.0],
        [0.0, f32::NAN, 100.0, 100.0],
        [0.0, 0.0, f32::NAN, 100.0],
        [0.0, 0.0, 100.0, f32::NAN],
        [f32::INFINITY, 0.0, 100.0, 100.0],
        [0.0, f32::NEG_INFINITY, 100.0, 100.0],
        [0.0, 0.0, 0.0, 100.0],
        [0.0, 0.0, 100.0, 0.0],
        [0.0, 0.0, -10.0, 100.0],
        [0.0, 0.0, 100.0, -10.0],
        [f32::MAX, 0.0, 10.0, 10.0],
    ] {
        assert!(
            rt.paint_rect_at_scale(bad_rect, 2.0).is_err(),
            "paint_rect_at_scale must reject invalid rect {bad_rect:?}"
        );
    }

    assert!(
        rt.paint_rect_at_scale([0.0, 0.0, 0.01, 10.0], 1.0).is_err(),
        "sub-pixel rect target must be rejected"
    );
    // 1440x900 @ 16x = 23040x14400 (> MAX_CAPTURE_DIM = 16384).
    assert!(
        rt.paint_rect_at_scale([0.0, 0.0, 1440.0, 900.0], 16.0).is_err(),
        "rect exceeding MAX_CAPTURE_DIM must be rejected"
    );
    // 1440x900 @ 8x = 11520x7200 (<= 16384 per side, > MAX_CAPTURE_BYTES = 256 MiB).
    assert!(
        rt.paint_rect_at_scale([0.0, 0.0, 1440.0, 900.0], 8.0).is_err(),
        "rect exceeding MAX_CAPTURE_BYTES must be rejected"
    );
    assert_eq!(rt.env.scale, 1.0, "rejected calls must not mutate env.scale");
}

#[test]
fn paint_rect_at_scale_4k_macro_shot_translates_preserves_clips_siblings_and_culls() {
    fn macro_window(_: &(), _: &mut Cx<()>) -> El {
        el().w_full()
            .h_full()
            .fill(Color { r: 0.05, g: 0.05, b: 0.08, a: 1.0 })
            .child(
                el().key("toolbar")
                    .absolute(120.0, 40.0)
                    .size(200.0, 100.0)
                    .clip_soft(0.0)
                    .mark(1)
                    .child(
                        el().key("card")
                            .absolute(10.0, 10.0)
                            .size(80.0, 40.0)
                            .radius(4.0)
                            .mark(2)
                            .fill(Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 })
                            .child(text("Hi").font(font_px(12.0)).color(Color::WHITE)),
                    )
                    .child(
                        el().key("clipped")
                            .absolute(180.0, 10.0)
                            .size(60.0, 20.0)
                            .mark(3)
                            .fill(Color { r: 0.9, g: 0.2, b: 0.2, a: 1.0 }),
                    ),
            )
            .child(
                el().key("sibling")
                    .absolute(180.0, 60.0)
                    .size(40.0, 30.0)
                    .mark(4)
                    .fill(Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 }),
            )
            .child(
                el().key("far")
                    .absolute(1100.0, 700.0)
                    .size(120.0, 60.0)
                    .mark(99)
                    .fill(Color { r: 1.0, g: 1.0, b: 0.0, a: 1.0 })
                    .child(text("FarAway").font(font_px(12.0)).color(Color::WHITE)),
            )
            .child(
                el().key("disjoint_clip")
                    .absolute(0.0, 0.0)
                    .size(40.0, 40.0)
                    .clip_soft(0.0)
                    .child(
                        el().size(1000.0, 1000.0)
                            .mark(88)
                            .fill(Color { r: 1.0, g: 0.0, b: 1.0, a: 1.0 }),
                    ),
            )
    }

    let mut rt = Runtime::new((), macro_window, (1440.0, 900.0), Env::new(true, 1.0));
    rt.track_marks = true;
    rt.frame(0.0);

    let live_bytes = instance_bytes(&rt.instances);
    let live_marks = rt.marks.clone();

    // Whole-window 16x (23040x14400) and 8x (11520x7200) exceed capture limits.
    assert!(rt.paint_at_scale(16.0).is_err());
    assert!(rt.paint_at_scale(8.0).is_err());

    // Macro 240x135 pt region at 16x fits cleanly into a 3840x2160 4K target.
    let scaled = rt
        .paint_rect_at_scale([100.0, 30.0, 240.0, 135.0], 16.0)
        .expect("240x135 at 16x succeeds");
    assert_eq!(scaled.size, (3840, 2160));
    assert_eq!(scaled.scale, 16.0);
    assert!(scaled.grayscale_text);
    assert_eq!(scaled.marks.len(), scaled.instances.len());

    // Inner card at window [130, 50, 80, 40] translates to [(130-100)*16, (50-30)*16, 80*16, 40*16]
    // and keeps its ancestor toolbar clip [120..320, 40..140] -> [320, 160, 3520, 1760].
    let card = scaled
        .instances
        .iter()
        .zip(&scaled.marks)
        .find(|(inst, &m)| m == 2 && inst.kind() == Some(Kind::Rect))
        .map(|(inst, _)| inst)
        .expect("translated card rect present");
    assert_eq!(card.rect, [480.0, 320.0, 1280.0, 640.0]);
    assert!((card.radii[0] - 64.0).abs() < 0.5);
    assert_eq!(card.clip, [320.0, 160.0, 3520.0, 1760.0]);

    // Clipped child at window [300, 50, 60, 20] keeps the ancestor right clip at x=3520.
    let clipped = scaled
        .instances
        .iter()
        .zip(&scaled.marks)
        .find(|(inst, &m)| m == 3 && inst.kind() == Some(Kind::Rect))
        .map(|(inst, _)| inst)
        .expect("clipped child rect present");
    assert_eq!(clipped.rect, [3200.0, 320.0, 960.0, 320.0]);
    assert_eq!(clipped.clip, [320.0, 160.0, 3520.0, 1760.0]);

    // Sibling outside the toolbar container is preserved in the cropped region.
    let sibling = scaled
        .instances
        .iter()
        .zip(&scaled.marks)
        .find(|(inst, &m)| m == 4 && inst.kind() == Some(Kind::Rect))
        .map(|(inst, _)| inst)
        .expect("overlapping sibling rect present");
    assert_eq!(sibling.rect, [1280.0, 480.0, 640.0, 480.0]);

    // Crisp 16x grayscale glyphs exist inside the card, and off-region elements are culled.
    let sg = glyphs_of(&scaled.instances);
    assert!(!sg.is_empty(), "expected 16x glyphs inside macro region");
    for g in &sg {
        assert_crisp_grayscale_glyph(g, "macro@16x");
        assert!(
            g.rect[0] >= 460.0 && g.rect[0] <= 1780.0 && g.rect[1] >= 300.0 && g.rect[1] <= 980.0,
            "unexpected off-region glyph at {:?}",
            g.rect
        );
    }
    assert!(!scaled.marks.contains(&99), "far off-region element must be culled");
    assert!(!scaled.marks.contains(&88), "disjoint-clip child must be culled");

    // Live runtime state must remain untouched.
    assert_eq!(rt.env.scale, 1.0);
    assert_eq!(instance_bytes(&rt.instances), live_bytes);
    assert_eq!(rt.marks, live_marks);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn frame_draw_ui_rect_at_scale_renders_cropped_region_and_preserves_window() {
    use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};

    let Some(gpu) = Gpu::test_headless_or_noop() else { return };

    fn ui(_: &(), _: &mut Cx<()>) -> El {
        el().w_full()
            .h_full()
            .fill(Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 })
            .child(
                el().absolute(100.0, 100.0)
                    .size(40.0, 20.0)
                    .clip_soft(0.0)
                    .child(el().size(80.0, 20.0).fill(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 })),
            )
            .child(
                el().absolute(110.0, 105.0)
                    .size(10.0, 10.0)
                    .fill(Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 }),
            )
            .child(
                el().absolute(900.0, 600.0)
                    .size(100.0, 100.0)
                    .fill(Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 }),
            )
    }

    let mut rt = Runtime::new((), ui, (1440.0, 900.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let win_target = Offscreen::new(&gpu.device, 1440, 900);
    let macro_4x = Offscreen::new(&gpu.device, 240, 120);
    let macro_2x = Offscreen::new(&gpu.device, 120, 60);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());

    {
        let mut frame = Frame {
            device: &gpu.device,
            queue: &gpu.queue,
            encoder: &mut encoder,
            target: &win_target.view,
            format: OFFSCREEN_FORMAT,
            size: (1440, 900),
            dt: 0.0,
            update_ms: 0.0,
            rt: &mut rt,
            ui: &mut renderer,
        };
        let high_scale = frame
            .paint_rect_at_scale([100.0, 100.0, 60.0, 30.0], 16.0)
            .expect("Frame::paint_rect_at_scale 16x");
        assert_eq!(high_scale.size, (960, 480));

        let size_4x = frame
            .draw_ui_rect_at_scale(
                &macro_4x.view,
                OFFSCREEN_FORMAT,
                wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                [100.0, 100.0, 60.0, 30.0],
                4.0,
            )
            .expect("Frame::draw_ui_rect_at_scale 4x");
        assert_eq!(size_4x, (240, 120));

        let size_2x = frame
            .paint_frame()
            .draw_ui_rect_at_scale(
                &macro_2x.view,
                OFFSCREEN_FORMAT,
                wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                [100.0, 100.0, 60.0, 30.0],
                2.0,
            )
            .expect("PaintFrame::draw_ui_rect_at_scale 2x");
        assert_eq!(size_2x, (120, 60));
    }

    macro_4x.copy(&mut encoder);
    macro_2x.copy(&mut encoder);
    let _submission = renderer.submit(&gpu.queue, encoder);

    let rgba_4x = macro_4x.read(&gpu.device);
    let rgba_2x = macro_2x.read(&gpu.device);
    let px = |buf: &[u8], w: u32, x: u32, y: u32| -> [u8; 4] {
        let i = ((y * w + x) * 4) as usize;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    };

    // 4x cropped target: red in [0..160, 0..80], blue sibling in [40..80, 20..60], black beyond clip.
    assert_eq!(px(&rgba_4x, 240, 10, 10), [255, 0, 0, 255]);
    assert_eq!(px(&rgba_4x, 240, 60, 40), [0, 0, 255, 255]);
    assert_eq!(px(&rgba_4x, 240, 180, 40), [0, 0, 0, 255]);
    assert_eq!(px(&rgba_4x, 240, 10, 100), [0, 0, 0, 255]);

    // 2x PaintFrame cropped target matches the same layout at half pixel coordinates.
    assert_eq!(px(&rgba_2x, 120, 5, 5), [255, 0, 0, 255]);
    assert_eq!(px(&rgba_2x, 120, 30, 20), [0, 0, 255, 255]);
    assert_eq!(px(&rgba_2x, 120, 90, 20), [0, 0, 0, 255]);
    assert_eq!(rt.env.scale, 1.0);
}
