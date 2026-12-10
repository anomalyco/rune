//! Deterministic unit and headless GPU render tests for `Runtime::paint_at_scale`,
//! `Runtime::paint_subtree_at_scale`, `Frame::paint_at_scale`, `Frame::draw_ui_at_scale`,
//! `Renderer::prepare_scaled`, and `Renderer::draw_scaled_target_range_with` (#4085).

use crate::compose::Frame;
use crate::render::{Instance, Kind};
use crate::text::{FontSmoothing, Icon};
use crate::{Color, Cx, El, Env, Runtime, Shape, TextStyle, el, icon, text};

static TEST_SQUARE_ICON: Icon = Icon::svg(
    "test-square",
    r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect x="2" y="2" width="12" height="12" fill="currentColor"/></svg>"#,
);

fn font_px(size: f32) -> TextStyle {
    TextStyle::new(size, 400.0)
}

fn instance_bytes(list: &[Instance]) -> Vec<u8> {
    bytemuck::cast_slice::<Instance, u8>(list).to_vec()
}

/// Returns every non-empty `KIND_GLYPH` quad in `list`.
///
/// In Rune's glyph encoding (`blend::glyph`), 1:1 rasterized atlas glyphs encode
/// `uv = [atlas_x, atlas_y, 0.0, 0.0]` (`span == 0` = direct unscaled texel load matching
/// `rect[2] x rect[3]`), while stretched/zoomed glyphs carry a non-zero `uv[2..4]`.
fn glyphs_of(list: &[Instance]) -> Vec<&Instance> {
    list.iter()
        .filter(|i| i.kind() == Some(Kind::Glyph) && i.rect[2] > 0.0 && i.rect[3] > 0.0)
        .collect()
}

/// Asserts that `g` is a grayscale, 1:1 rasterized glyph (not LCD subpixel and not magnified from
/// a smaller atlas mask).
fn assert_crisp_grayscale_glyph(g: &Instance, ctx: &str) {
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