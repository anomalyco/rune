//! Baseline parity and shader-validation tests for Windfoil `outline_rgb`.

use super::*;
use crate::color::Color;
use crate::pixels::ImageAtlas;
use crate::render::cpu_boot::{HalfRounding, Pixels, Scene, Target, drift, paint};
use crate::text::{FontSmoothing, TextSystem};
use crate::tok::TextStyle;

fn build_subpixel_outline_scene(
    smoothing: FontSmoothing,
    zoom: f32,
) -> (TextSystem, Vec<Instance>, (u32, u32), [f32; 4]) {
    let (w, h) = (360u32, 110u32);
    let clear = Color { r: 0.96, g: 0.96, b: 0.95, a: 1.0 }.premul_srgb(1.0);
    let ink = Color { r: 0.11, g: 0.12, b: 0.14, a: 1.0 }.premul_srgb(1.0);
    let mut text = TextSystem::default();
    text.set_font_smoothing(smoothing);
    text.atlas.outlines.set_support(crate::text::outline::Support::Drawn);

    let mut instances = Vec::new();
    let sample = "eQg@Ws08&a Hamburgefonstiv 123";
    let mut y = 8.0f32;
    for &(pt, frac_x) in &[(11.0f32, 0.0f32), (14.0, 0.33), (20.0, 0.67)] {
        let style = TextStyle::new(pt, 400.0);
        let layout = text.layout_rich(sample, &[], style, 1.0, None);
        let mut quads = Vec::new();
        // Emit direct outline quads (Outline { coverage: 2 } for WindfoilRgb)
        // so the fragment shader runs `outline_rgb` on every pixel of every glyph.
        text.set_emit(crate::text::outline::Emit::Outline);
        text.glyphs_for_layout(&layout, 1.0, [12.0 + frac_x, y], true, &mut quads);
        text.set_emit(crate::text::outline::Emit::Atlas);
        for q in quads {
            let Some(mut o) = q.outline else { continue };
            o.zoom = zoom;
            o.coverage = 2;
            let x0 = o.pen[0] + (q.rect[0] - o.pen[0]) * zoom;
            let y0 = o.pen[1] + (q.rect[1] - o.pen[1]) * zoom;
            instances.push(Instance {
                rect: [x0, y0, q.rect[2] * zoom, q.rect[3] * zoom],
                radii: [o.pen[0], o.pen[1], o.scale, o.zoom],
                fill: ink,
                border: [o.record as f32, o.hint as f32, o.radius, o.coverage as f32],
                params: [0.0, KIND_GLYPH, 0.0, 1.0],
                uv: [0.0; 4],
                clip: NO_CLIP,
                fade: [0; 4],
            });
        }
        y += pt * zoom + 12.0;
    }
    text.atlas.lcd = true;
    text.atlas.lcd_wanted = true;
    (text, instances, (w, h), clear)
}

#[test]
fn windfoil_outline_rgb_matches_three_call_cpu_reference() {
    let Some(gpu) = Gpu::test_headless() else { return };
    if !gpu.device.features().contains(wgpu::Features::DUAL_SOURCE_BLENDING) {
        return;
    }
    let format = wgpu::TextureFormat::Bgra8Unorm;
    for &zoom in &[1.0f32, 1.37] {
        let (mut text, instances, size, clear) = build_subpixel_outline_scene(FontSmoothing::WindfoilRgb, zoom);
        assert!(!instances.is_empty(), "expected outline_rgb glyph instances");
        assert!(text.atlas.outlines.has_records(), "expected outline records");

        let mut renderer = Renderer::new(&gpu.device, format);
        renderer.set_srgb_blend(true);
        // Ensure Windfoil + dual-source subpixel pipeline are active on macOS too.
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut text.atlas, &instances, size);
        renderer.compile_subpixel_now(&gpu.device).expect("dual-source Windfoil pipeline must compile");
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut text.atlas, &instances, size);

        let target = Offscreen::with_format(&gpu.device, size.0, size.1, format);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, clear);
        target.copy(&mut enc);
        renderer.submit(&gpu.queue, enc);
        let gpu_px = target.read(&gpu.device);

        // CPU boot runs the exact 3-call `outline::coverage(local - third / local / local + third)` reference.
        let images = ImageAtlas::default();
        let half = HalfRounding::of_vendor(gpu.adapter.get_info().vendor);
        let scene = Scene::new(&instances, &text.atlas, &images, size, clear)
            .srgb_blend(true)
            .half_rounding(half);
        let mut cpu_px = vec![0u8; (size.0 * size.1 * 4) as usize];
        paint(&scene, &mut Target::new(&mut cpu_px, size.0, size.1), 1)
            .expect("CPU reference paints outline_rgb");

        // Confirm real subpixel ink was drawn (RGB channels differ on glyph edges).
        let subpixel_edges = gpu_px
            .chunks_exact(4)
            .filter(|p| p[0] != p[2] && (p[0] as i32 - p[2] as i32).abs() >= 10)
            .count();
        assert!(subpixel_edges > 50, "expected subpixel-colored edges (zoom={zoom}), got {subpixel_edges}");

        let d = drift(
            Pixels::bgra(&cpu_px, size.0, size.1, size.0 as usize * 4),
            Pixels::bgra(&gpu_px, size.0, size.1, size.0 as usize * 4),
        );
        assert!(
            d.max <= 1,
            "outline_rgb GPU vs 3-call CPU reference drifted > 1 LSB at zoom={zoom}: {d:?}"
        );
    }
}

#[test]
fn windfoil_and_dual_wgsl_validate_with_naga() {
    use wgpu::naga::{front::wgsl, valid::{Capabilities, ValidationFlags, Validator}};
    let windfoil = super::variant::windfoil_wgsl();
    let m = wgsl::parse_str(windfoil).expect("parse windfoil WGSL");
    Validator::new(ValidationFlags::all(), Capabilities::all())
        .validate(&m)
        .expect("validate windfoil WGSL");

    let dual = super::variant::dual_wgsl().expect("dual_wgsl");
    let dm = wgsl::parse_str(&dual).expect("parse dual WGSL");
    Validator::new(ValidationFlags::all(), Capabilities::all())
        .validate(&dm)
        .expect("validate dual WGSL");

    // Ensure outline_rgb performs a single curve-traversal pass rather than calling outline_coverage 3x.
    let rgb_body = windfoil
        .split("fn outline_rgb(")
        .nth(1)
        .and_then(|s| s.split("fn lcd_mask(").next())
        .expect("fn outline_rgb body");
    assert!(
        !rgb_body.contains("outline_coverage("),
        "outline_rgb must integrate all 3 subpixels in one pass instead of calling outline_coverage"
    );
}
