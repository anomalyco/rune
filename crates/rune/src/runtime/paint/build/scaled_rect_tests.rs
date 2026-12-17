//! Unit and headless GPU tests for region-cropped scaled painting (`Runtime::paint_rect_at_scale`,
//! `Frame::paint_rect_at_scale`, `Frame::draw_ui_rect_at_scale`, `PaintFrame::paint_rect_at_scale`,
//! `PaintFrame::draw_ui_rect_at_scale`).

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::tests::{assert_crisp_grayscale_glyph, font_px, glyphs_of, instance_bytes};
use crate::compose::Frame;
use crate::render::Kind;
use crate::{Color, Cx, El, Env, Runtime, el, text};

fn sample_window(_: &(), _: &mut Cx<()>) -> El {
    el().w_full()
        .h_full()
        .fill(Color { r: 0.1, g: 0.1, b: 0.12, a: 1.0 })
        .child(
            el().key("card")
                .absolute(20.0, 12.0)
                .size(160.0, 64.0)
                .radius(8.0)
                .fill(Color { r: 0.2, g: 0.4, b: 0.9, a: 1.0 })
                .child(text("Hello Rune").font(font_px(16.0)).color(Color::WHITE)),
        )
}

#[test]
fn paint_rect_at_scale_rejects_unbuilt_invalid_rects_and_oversized_targets() {
    let mut rt = Runtime::new((), sample_window, (1440.0, 900.0), Env::new(true, 1.0));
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
        .find(|(inst, m)| **m == 2 && inst.kind() == Some(Kind::Rect))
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
        .find(|(inst, m)| **m == 3 && inst.kind() == Some(Kind::Rect))
        .map(|(inst, _)| inst)
        .expect("clipped child rect present");
    assert_eq!(clipped.rect, [3200.0, 320.0, 960.0, 320.0]);
    assert_eq!(clipped.clip, [320.0, 160.0, 3520.0, 1760.0]);

    // Sibling outside the toolbar container is preserved in the cropped region.
    let sibling = scaled
        .instances
        .iter()
        .zip(&scaled.marks)
        .find(|(inst, m)| **m == 4 && inst.kind() == Some(Kind::Rect))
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

#[test]
fn paint_rect_at_scale_respects_ui_zoom_coordinate_space() {
    fn zoomed_view(_: &(), cx: &mut Cx<()>) -> El {
        cx.zoom(2.0);
        el().w_full()
            .h_full()
            .fill(Color { r: 0.05, g: 0.05, b: 0.08, a: 1.0 })
            .child(
                el().key("target")
                    .absolute(50.0, 20.0)
                    .size(40.0, 30.0)
                    .mark(7)
                    .fill(Color { r: 0.1, g: 0.6, b: 0.9, a: 1.0 }),
            )
    }

    let mut rt = Runtime::new((), zoomed_view, (400.0, 200.0), Env::new(true, 1.0));
    rt.track_marks = true;
    rt.frame(0.0);

    assert_eq!(rt.zoom(), 2.0);
    assert_eq!(rt.window_viewport(), (400.0, 200.0));
    assert_eq!(rt.viewport(), (200.0, 100.0));

    // Full window_viewport rect matches paint_at_scale(6.0) dimensions exactly.
    let full_window = rt.paint_at_scale(6.0).expect("zoomed paint_at_scale");
    let full_rect = rt
        .paint_rect_at_scale([0.0, 0.0, 400.0, 200.0], 6.0)
        .expect("zoomed full-window rect");
    assert_eq!(full_rect.size, full_window.size);
    assert_eq!(full_rect.size, (1200, 600));

    // Target element in view points [50, 20, 40, 30] sits at window points [100, 40, 80, 60].
    let target_window_rect = rt.to_window([50.0, 20.0, 40.0, 30.0]);
    assert_eq!(target_window_rect, [100.0, 40.0, 80.0, 60.0]);
    let cropped = rt
        .paint_rect_at_scale(target_window_rect, 6.0)
        .expect("zoomed target crop");
    assert_eq!(cropped.size, (240, 180));

    let box_inst = cropped
        .instances
        .iter()
        .zip(&cropped.marks)
        .find(|(inst, m)| **m == 7 && inst.kind() == Some(Kind::Rect))
        .map(|(inst, _)| inst)
        .expect("zoomed target rect present");
    assert_eq!(box_inst.rect, [0.0, 0.0, 240.0, 180.0]);
}

#[test]
fn paint_rect_at_scale_preserves_outside_element_whose_outline_bleeds_into_crop() {
    fn outline_scene(_: &(), _: &mut Cx<()>) -> El {
        el().w_full()
            .h_full()
            .fill(Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 })
            .child(
                // Box spans x=70..92 (outside crop x>=100), but outline width=6 + offset=6 reaches x=104.
                el().key("near_outline")
                    .absolute(70.0, 50.0)
                    .size(22.0, 40.0)
                    .outline(6.0, 6.0, Color::WHITE)
                    .mark(11),
            )
            .child(
                // Box spans x=10..32, outline reaches x=44 (well outside crop x>=100).
                el().key("far_outline")
                    .absolute(10.0, 50.0)
                    .size(22.0, 40.0)
                    .outline(6.0, 6.0, Color::WHITE)
                    .mark(12),
            )
    }

    let mut rt = Runtime::new((), outline_scene, (400.0, 200.0), Env::new(true, 1.0));
    rt.track_marks = true;
    rt.frame(0.0);

    let scaled = rt
        .paint_rect_at_scale([100.0, 40.0, 120.0, 80.0], 2.0)
        .expect("crop with bleeding outline");
    assert_eq!(scaled.size, (240, 160));

    let ring = scaled
        .instances
        .iter()
        .zip(&scaled.marks)
        .find(|(inst, m)| **m == 11 && inst.kind() == Some(Kind::Rect) && inst.params[0] > 0.0)
        .map(|(inst, _)| inst)
        .expect("outline bleeding into crop must not be culled");
    // At 2x: r=[140, 100, 44, 80], g=24 -> outline rect=[116, 76, 92, 128]; minus origin [200, 80] = [-84, -4, 92, 128].
    assert_eq!(ring.rect, [-84.0, -4.0, 92.0, 128.0]);
    assert!(!scaled.marks.contains(&12), "far outline outside crop must be culled");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn frame_draw_ui_rect_at_scale_renders_cropped_region_and_preserves_window() {
    use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};

    let Some(gpu) = Gpu::test_headless() else { return };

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
                rune_gpu::LoadOp::Clear(rune_gpu::Color::BLACK),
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
                rune_gpu::LoadOp::Clear(rune_gpu::Color::BLACK),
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

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn frame_draw_ui_rect_at_scale_preserves_backdrop_blur_across_crop_edge() {
    use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};

    let Some(gpu) = Gpu::test_headless() else { return };

    fn glass_scene(_: &(), _: &mut Cx<()>) -> El {
        el().w_full()
            .h_full()
            .fill(Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 })
            .child(
                // Bright red strip strictly outside the left edge of crop [100, 40, 60, 80].
                el().absolute(76.0, 40.0)
                    .size(24.0, 80.0)
                    .fill(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 }),
            )
            .child(
                // Dark blue background inside the crop.
                el().absolute(100.0, 40.0)
                    .size(60.0, 80.0)
                    .fill(Color { r: 0.0, g: 0.0, b: 0.25, a: 1.0 }),
            )
            .child(
                // Frosted panel covering the crop; its left edge blurs the outside-crop red strip.
                el().absolute(100.0, 40.0)
                    .size(60.0, 80.0)
                    .backdrop_blur(6.0),
            )
    }

    let mut rt = Runtime::new((), glass_scene, (320.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let crop_rect = [100.0, 40.0, 60.0, 80.0];
    let scaled = rt.paint_rect_at_scale(crop_rect, 2.0).expect("cropped backdrop blur");
    assert_eq!(scaled.size, (120, 160));
    assert!(scaled.backdrop_pad[0] > 0, "left crop edge must retain backdrop-blur halo");

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let win_target = Offscreen::new(&gpu.device, 320, 160);
    let full_2x = Offscreen::new(&gpu.device, 640, 320);
    let crop_2x = Offscreen::new(&gpu.device, 120, 160);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());

    {
        let mut frame = Frame {
            device: &gpu.device,
            queue: &gpu.queue,
            encoder: &mut encoder,
            target: &win_target.view,
            format: OFFSCREEN_FORMAT,
            size: (320, 160),
            dt: 0.0,
            update_ms: 0.0,
            rt: &mut rt,
            ui: &mut renderer,
        };
        assert_eq!(
            frame
                .draw_ui_at_scale(
                    &full_2x.view,
                    OFFSCREEN_FORMAT,
                    rune_gpu::LoadOp::Clear(rune_gpu::Color::BLACK),
                    2.0,
                )
                .expect("full 2x render"),
            (640, 320)
        );
        assert_eq!(
            frame
                .draw_ui_rect_at_scale(
                    &crop_2x.view,
                    OFFSCREEN_FORMAT,
                    rune_gpu::LoadOp::Clear(rune_gpu::Color::BLACK),
                    crop_rect,
                    2.0,
                )
                .expect("cropped 2x render"),
            (120, 160)
        );
    }

    full_2x.copy(&mut encoder);
    crop_2x.copy(&mut encoder);
    let _submission = renderer.submit(&gpu.queue, encoder);

    let full_rgba = full_2x.read(&gpu.device);
    let crop_rgba = crop_2x.read(&gpu.device);
    let px = |buf: &[u8], w: u32, x: u32, y: u32| -> [u8; 4] {
        let i = ((y * w + x) * 4) as usize;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    };

    // Near the left crop edge (x=2, y=80 -> full x=202, y=160), red from outside the crop bleeds in.
    let full_edge = px(&full_rgba, 640, 202, 160);
    let crop_edge = px(&crop_rgba, 120, 2, 80);
    assert!(
        full_edge[0] >= 40 && crop_edge[0] >= 40,
        "expected outside-crop red bleed across backdrop-blur edge (full={full_edge:?}, crop={crop_edge:?})"
    );
    for ch in 0..4 {
        assert!(
            (i32::from(crop_edge[ch]) - i32::from(full_edge[ch])).abs() <= 20,
            "cropped backdrop-blur edge diverged from full-frame render on channel {ch} (full={full_edge:?}, crop={crop_edge:?})"
        );
    }

    // Farther inside the glass panel (x=100, y=80 -> full x=300, y=160), red stays near zero.
    let full_inner = px(&full_rgba, 640, 300, 160);
    let crop_inner = px(&crop_rgba, 120, 100, 80);
    assert!(crop_inner[0] <= 10, "unexpected red deep inside glass panel: {crop_inner:?}");
    for ch in 0..4 {
        assert!(
            (i32::from(crop_inner[ch]) - i32::from(full_inner[ch])).abs() <= 8,
            "cropped backdrop-blur interior diverged from full-frame render on channel {ch} (full={full_inner:?}, crop={crop_inner:?})"
        );
    }
}

#[test]
fn paint_rect_at_scale_hits_isolated_text_quads_warmly_without_polluting_live_cache() {
    let mut rt = Runtime::new((), sample_window, (240.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let text_node_id = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.has_text())
        .expect("sample_window text node")
        .id;
    let live_bytes_before = instance_bytes(&rt.instances);
    let live_quads_before = rt.core().paint.text_quads.or_init().len();
    let live_cache_bytes_before = rt.core().paint.text_quads.or_init().bytes();
    let live_ptr_cap_before = rt
        .core()
        .paint
        .text_quads.or_init()
        .instance_ptr_and_cap(text_node_id, 0)
        .expect("live text_quads entry for text node");
    let live_pages_before = rt
        .core()
        .paint
        .text_quads.or_init()
        .cached_pages(text_node_id, 0)
        .expect("live cached pages")
        .to_vec();
    assert!(live_quads_before > 0, "live build should populate live text_quads");
    assert_eq!(rt.core().paint.isolated_text_quads.or_init().len(), 0);

    // First scaled crop populates persistent `isolated_text_quads` without mutating live `text_quads`.
    let first = rt
        .paint_rect_at_scale([0.0, 0.0, 200.0, 100.0], 2.0)
        .expect("first paint_rect_at_scale");
    assert!(
        rt.core().paint.isolated_text_quads.or_init().len() > 0,
        "scaled paint must populate persistent isolated_text_quads"
    );
    let iso_ptr_cap = rt
        .core()
        .paint
        .isolated_text_quads.or_init()
        .instance_ptr_and_cap(text_node_id, 0)
        .expect("isolated_text_quads entry for text node");
    assert_ne!(
        iso_ptr_cap.0, live_ptr_cap_before.0,
        "isolated_text_quads must own distinct quad storage from live text_quads"
    );
    assert_eq!(rt.core().paint.text_quads.or_init().len(), live_quads_before);
    assert_eq!(rt.core().paint.text_quads.or_init().bytes(), live_cache_bytes_before);
    assert_eq!(
        rt.core().paint.text_quads.or_init().instance_ptr_and_cap(text_node_id, 0),
        Some(live_ptr_cap_before),
        "live text_quads entry buffer must remain completely untouched"
    );
    assert_eq!(
        rt.core().paint.text_quads.or_init().cached_pages(text_node_id, 0),
        Some(live_pages_before.as_slice()),
        "live text_quads cached pages must remain completely untouched"
    );
    assert_eq!(instance_bytes(&rt.instances), live_bytes_before);

    // Repeated scaled crop hits `isolated_text_quads` warmly with bit-identical Instance output.
    let copied_before = rt.core().paint.quads_copied();
    let second = rt
        .paint_rect_at_scale([0.0, 0.0, 200.0, 100.0], 2.0)
        .expect("second paint_rect_at_scale");
    assert!(
        rt.core().paint.quads_copied() > copied_before,
        "repeated paint_rect_at_scale must hit isolated_text_quads warmly"
    );
    assert_eq!(
        instance_bytes(&first.instances),
        instance_bytes(&second.instances),
        "warm isolated_text_quads hit must produce bit-identical Instance output"
    );
    assert_eq!(
        rt.core().paint.text_quads.or_init().instance_ptr_and_cap(text_node_id, 0),
        Some(live_ptr_cap_before)
    );

    // Subpixel LCD live window keeps grayscale isolated quads strictly separated from live LCD quads.
    rt.set_font_smoothing(crate::text::FontSmoothing::ClearType);
    rt.frame(0.0);
    let live_lcd_quads = rt.core().paint.text_quads.or_init().len();
    let live_lcd_bytes = rt.core().paint.text_quads.or_init().bytes();
    let live_lcd_ptr_cap = rt
        .core()
        .paint
        .text_quads.or_init()
        .instance_ptr_and_cap(text_node_id, 0)
        .expect("live ClearType text_quads entry");
    let live_lcd_pages = rt
        .core()
        .paint
        .text_quads.or_init()
        .cached_pages(text_node_id, 0)
        .expect("live ClearType cached pages")
        .to_vec();
    let lcd_first = rt
        .paint_rect_at_scale([0.0, 0.0, 200.0, 100.0], 2.0)
        .expect("scaled under ClearType");
    let copied_lcd_before = rt.core().paint.quads_copied();
    let lcd_second = rt
        .paint_rect_at_scale([0.0, 0.0, 200.0, 100.0], 2.0)
        .expect("second scaled under ClearType");
    assert!(rt.core().paint.quads_copied() > copied_lcd_before);
    assert_eq!(instance_bytes(&lcd_first.instances), instance_bytes(&lcd_second.instances));
    for g in glyphs_of(&lcd_second.instances) {
        assert_crisp_grayscale_glyph(g, "ClearType isolated_text_quads warm hit");
    }
    assert_eq!(rt.core().text.font_smoothing(), crate::text::FontSmoothing::ClearType);
    assert_eq!(rt.core().paint.text_quads.or_init().len(), live_lcd_quads);
    assert_eq!(rt.core().paint.text_quads.or_init().bytes(), live_lcd_bytes);
    assert_eq!(
        rt.core().paint.text_quads.or_init().instance_ptr_and_cap(text_node_id, 0),
        Some(live_lcd_ptr_cap),
        "live ClearType text_quads buffer must remain untouched across scaled repaints"
    );
    assert_eq!(
        rt.core().paint.text_quads.or_init().cached_pages(text_node_id, 0),
        Some(live_lcd_pages.as_slice()),
        "live ClearType cached pages must remain untouched across scaled repaints"
    );

    // Active `trim_unused()` preserves seen mounted entries; idle `rest()` and hidden-window
    // mask drops clear `isolated_text_quads` and pooled scratch.
    rt.core_mut().trim_unused();
    assert!(
        rt.core().paint.isolated_text_quads.or_init().len() > 0,
        "trim_unused keeps mounted seen isolated_text_quads warm"
    );
    rt.rest();
    assert_eq!(
        rt.core().paint.isolated_text_quads.or_init().len(),
        0,
        "idle rest() must clear isolated_text_quads"
    );

    let _ = rt
        .paint_rect_at_scale([0.0, 0.0, 200.0, 100.0], 2.0)
        .expect("re-warm isolated_text_quads");
    assert!(rt.core().paint.isolated_text_quads.or_init().len() > 0);
    rt.core_mut().drop_hidden_masks();
    assert_eq!(
        rt.core().paint.isolated_text_quads.or_init().len(),
        0,
        "drop_hidden_masks() must clear isolated_text_quads"
    );

    let _ = rt
        .paint_rect_at_scale([0.0, 0.0, 200.0, 100.0], 2.0)
        .expect("re-warm isolated_text_quads before release_hidden");
    assert!(rt.core().paint.isolated_text_quads.or_init().len() > 0);
    rt.core_mut().paint.release_hidden();
    assert_eq!(
        rt.core().paint.isolated_text_quads.or_init().len(),
        0,
        "PaintState::release_hidden() must clear isolated_text_quads"
    );
}
