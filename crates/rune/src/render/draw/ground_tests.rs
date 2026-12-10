use bytemuck::Zeroable as _;

use super::ground::{
    GroundFill, clear_matches_ground, cleared_ground_range, format_matches_blend, ground_of,
};
use crate::render::{
    Instance, KIND_BACKDROP_BLUR, KIND_DASHED, KIND_EFFECT, KIND_GLYPH, KIND_GRADIENT, KIND_IMAGE,
    KIND_INSET, KIND_LAYER, KIND_LAYER_END, KIND_RADIAL, KIND_RECT, KIND_SEGMENT, KIND_SHADOW,
    KIND_TRIANGLE, NO_CLIP, pack_clip_radii, pack_fade,
};

fn full_rect(viewport: (u32, u32), fill: [f32; 4]) -> Instance {
    Instance {
        rect: [0.0, 0.0, viewport.0 as f32, viewport.1 as f32],
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn wgpu_color(c: [f32; 4]) -> wgpu::Color {
    wgpu::Color { r: f64::from(c[0]), g: f64::from(c[1]), b: f64::from(c[2]), a: f64::from(c[3]) }
}

#[test]
fn ground_of_accepts_plain_opaque_full_target_rects() {
    let vp = (1179, 2556);
    let fill = [0.95468706, 0.95468706, 0.95468706, 1.0];

    assert_eq!(ground_of(Some(&full_rect(vp, fill)), vp, true), Some(GroundFill { fill, srgb_blend: true }));
    assert_eq!(ground_of(Some(&full_rect(vp, fill)), vp, false), Some(GroundFill { fill, srgb_blend: false }));

    let exact_clip = Instance { clip: [0.0, 0.0, vp.0 as f32, vp.1 as f32], ..full_rect(vp, fill) };
    assert_eq!(ground_of(Some(&exact_clip), vp, true), Some(GroundFill { fill, srgb_blend: true }));

    let oversized = Instance {
        rect: [-8.0, -4.0, vp.0 as f32 + 16.0, vp.1 as f32 + 8.0],
        params: [0.0, KIND_RECT, 0.5, 1.0],
        ..full_rect(vp, fill)
    };
    assert_eq!(ground_of(Some(&oversized), vp, true), Some(GroundFill { fill, srgb_blend: true }));

    let wide = [1.22, -0.04, 0.85, 1.0];
    assert_eq!(ground_of(Some(&full_rect((64, 64), wide)), (64, 64), false), Some(GroundFill { fill: wide, srgb_blend: false }));
    assert_eq!(
        ground_of(Some(&full_rect((1, 1), [0.2, 0.4, 0.6, 1.0])), (1, 1), true),
        Some(GroundFill { fill: [0.2, 0.4, 0.6, 1.0], srgb_blend: true }),
    );
}

#[test]
fn ground_of_rejects_non_plain_or_partial_instances() {
    let vp = (320, 240);
    let fill = [0.2, 0.3, 0.4, 1.0];
    let base = full_rect(vp, fill);

    assert_eq!(ground_of(None, vp, true), None);
    assert_eq!(ground_of(Some(&base), (0, 240), true), None);
    assert_eq!(ground_of(Some(&base), (320, 0), true), None);

    for kind in [
        KIND_SHADOW, KIND_GLYPH, KIND_INSET, KIND_GRADIENT, KIND_SEGMENT, KIND_TRIANGLE,
        KIND_IMAGE, KIND_LAYER, KIND_LAYER_END, KIND_DASHED, KIND_RADIAL, KIND_EFFECT,
        KIND_BACKDROP_BLUR, f32::NAN,
    ] {
        let mut i = base;
        i.params[1] = kind;
        assert_eq!(ground_of(Some(&i), vp, true), None, "kind {kind:?} must not qualify");
    }

    for r in [1.0, 12.0, -8.0, f32::NAN] {
        for corner in 0..4 {
            let mut i = base;
            i.radii[corner] = r;
            assert_eq!(ground_of(Some(&i), vp, true), None, "radii[{corner}]={r:?} must not qualify");
        }
    }

    for bw in [0.5, 2.0, -1.0, f32::NAN] {
        let mut i = base;
        i.params[0] = bw;
        assert_eq!(ground_of(Some(&i), vp, true), None, "border width {bw:?} must not qualify");
    }
    for soft in [0.51, 2.0, -0.5, -10.0, f32::NAN, f32::INFINITY] {
        let mut i = base;
        i.params[2] = soft;
        assert_eq!(ground_of(Some(&i), vp, true), None, "softness {soft:?} must not qualify");
    }

    assert_eq!(ground_of(Some(&Instance { uv: [0.25, 0.0, 0.0, -1.0], ..base }), vp, true), None);
    assert_eq!(ground_of(Some(&Instance { uv: [0.0, 0.0, -100.0, 20.0], ..base }), vp, true), None);
    assert_eq!(ground_of(Some(&Instance { uv: [1.0, 0.0, 0.0, 0.0], ..base }), vp, true), None);

    for bad_fill in [
        [0.2, 0.3, 0.4, 0.99],
        [0.2, 0.3, 0.4, 0.5],
        [0.0, 0.0, 0.0, 0.0],
        [0.2, 0.3, 0.4, 1.01],
        [0.2, 0.3, 0.4, f32::NAN],
        [f32::NAN, 0.3, 0.4, 1.0],
        [0.2, f32::INFINITY, 0.4, 1.0],
        [0.2, 0.3, f32::NEG_INFINITY, 1.0],
    ] {
        assert_eq!(ground_of(Some(&full_rect(vp, bad_fill)), vp, true), None, "fill {bad_fill:?}");
    }

    for bad_rect in [
        [0.25, 0.0, 320.0, 240.0],
        [0.0, 0.25, 320.0, 240.0],
        [0.0, 0.0, 319.75, 240.0],
        [0.0, 0.0, 320.0, 239.75],
        [0.0, 0.0, 0.0, 240.0],
        [0.0, 0.0, 320.0, -10.0],
        [-2e6, 0.0, 3e6, 240.0],
        [f32::NAN, 0.0, 320.0, 240.0],
        [0.0, 0.0, f32::INFINITY, 240.0],
    ] {
        assert_eq!(ground_of(Some(&Instance { rect: bad_rect, ..base }), vp, true), None, "rect {bad_rect:?}");
    }

    for bad_clip in [
        [0.1, 0.0, 320.0, 240.0],
        [0.0, 0.1, 320.0, 240.0],
        [0.0, 0.0, 319.9, 240.0],
        [0.0, 0.0, 320.0, 239.9],
        [100.0, 100.0, 50.0, 50.0],
        [f32::NEG_INFINITY, 0.0, 320.0, 240.0],
        [0.0, 0.0, f32::NAN, 240.0],
    ] {
        assert_eq!(ground_of(Some(&Instance { clip: bad_clip, ..base }), vp, true), None, "clip {bad_clip:?}");
    }

    let clip = [0.0, 0.0, 320.0, 240.0];
    let faded = Instance { clip, fade: pack_fade([0.0, 16.0, 0.0, 0.0], clip, clip), ..base };
    assert_eq!(ground_of(Some(&faded), vp, true), None);

    let rounded_clip = Instance { clip, fade: [0, 0, 0, pack_clip_radii(clip, [12.0; 4])], ..base };
    assert_eq!(ground_of(Some(&rounded_clip), vp, true), None);
}

#[test]
fn cleared_ground_range_enforces_exact_match_and_fail_closed_guards() {
    use wgpu::TextureFormat as F;

    let srgb_fill = [0.7353569, 0.7353569, 0.7353569, 1.0];
    let linear_fill = [0.5, 0.5, 0.5, 1.0];
    let srgb_ground = Some(GroundFill { fill: srgb_fill, srgb_blend: true });
    let lin_ground = Some(GroundFill { fill: linear_fill, srgb_blend: false });
    let clear_srgb = wgpu::LoadOp::Clear(wgpu_color(srgb_fill));
    let clear_lin = wgpu::LoadOp::Clear(wgpu_color(linear_fill));

    // Exact match on cleared whole passes skips index 0.
    assert_eq!(cleared_ground_range(srgb_ground, true, F::Rgba8Unorm, false, true, &clear_srgb, 0..12), 1..12);
    assert_eq!(cleared_ground_range(srgb_ground, true, F::Bgra8Unorm, false, true, &clear_srgb, 0..1), 1..1);
    assert_eq!(cleared_ground_range(lin_ground, false, F::Rgba8UnormSrgb, false, true, &clear_lin, 0..4), 1..4);
    assert_eq!(cleared_ground_range(lin_ground, false, F::Rgba16Float, false, true, &clear_lin, 0..4), 1..4);
    assert_eq!(cleared_ground_range(srgb_ground, true, F::Rgba16Float, false, true, &clear_srgb, 0..4), 1..4);

    // Partial damage / retained load (`LoadOp::Load`) never skips.
    assert_eq!(cleared_ground_range(srgb_ground, true, F::Rgba8Unorm, false, true, &wgpu::LoadOp::Load, 0..12), 0..12);

    // Mismatched clear colour (1 ULP delta, transparent, linear-vs-sRGB, NaN) never skips.
    let one_ulp = [f32::from_bits(srgb_fill[0].to_bits() + 1), srgb_fill[1], srgb_fill[2], 1.0];
    for bad_clear in [
        wgpu_color(one_ulp),
        wgpu_color(linear_fill),
        wgpu::Color::TRANSPARENT,
        wgpu::Color::BLACK,
        wgpu::Color { r: f64::NAN, g: 0.0, b: 0.0, a: 1.0 },
    ] {
        assert!(!clear_matches_ground(bad_clear, srgb_fill));
        let load = wgpu::LoadOp::Clear(bad_clear);
        assert_eq!(cleared_ground_range(srgb_ground, true, F::Rgba8Unorm, false, true, &load, 0..12), 0..12);
    }

    // `srgb_blend` mismatch against prepared ground or target format never skips.
    assert!(!format_matches_blend(F::Rgba8Unorm, false));
    assert!(!format_matches_blend(F::Bgra8Unorm, false));
    assert!(!format_matches_blend(F::Rgba8UnormSrgb, true));
    assert!(!format_matches_blend(F::Bgra8UnormSrgb, true));
    assert!(!format_matches_blend(F::R8Unorm, true));
    assert_eq!(cleared_ground_range(srgb_ground, false, F::Rgba8UnormSrgb, false, true, &clear_srgb, 0..5), 0..5);
    assert_eq!(cleared_ground_range(lin_ground, false, F::Rgba8Unorm, false, true, &clear_lin, 0..5), 0..5);
    assert_eq!(cleared_ground_range(srgb_ground, true, F::Rgba8UnormSrgb, false, true, &clear_srgb, 0..5), 0..5);

    // Active native surfaces, non-"vs" entry, sub-ranges starting > 0, empty range, or missing ground never skip.
    assert_eq!(cleared_ground_range(srgb_ground, true, F::Rgba8Unorm, true, true, &clear_srgb, 0..5), 0..5);
    assert_eq!(cleared_ground_range(srgb_ground, true, F::Rgba8Unorm, false, false, &clear_srgb, 0..5), 0..5);
    assert_eq!(cleared_ground_range(srgb_ground, true, F::Rgba8Unorm, false, true, &clear_srgb, 1..5), 1..5);
    assert_eq!(cleared_ground_range(srgb_ground, true, F::Rgba8Unorm, false, true, &clear_srgb, 0..0), 0..0);
    assert_eq!(cleared_ground_range(None, true, F::Rgba8Unorm, false, true, &clear_srgb, 0..5), 0..5);
}

#[cfg(not(target_arch = "wasm32"))]
mod gpu_tests {
    use super::{full_rect, wgpu_color};
    use crate::render::{
        Gpu, Instance, KIND_LAYER, KIND_RECT, KeptDraw, NO_CLIP, OFFSCREEN_FORMAT,
        OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer,
    };
    use crate::{Color, Cx, El, Env, Runtime, col, el};
    use bytemuck::Zeroable as _;

    fn opaque(r: f32, g: f32, b: f32) -> Color {
        Color { r, g, b, a: 1.0 }
    }

    fn render_pixels(
        gpu: &Gpu,
        renderer: &mut Renderer,
        atlas: &mut crate::text::Atlas,
        instances: &[Instance],
        size: (u32, u32),
        format: wgpu::TextureFormat,
        clear: [f32; 4],
    ) -> Vec<u8> {
        let target = Offscreen::with_format(&gpu.device, size.0, size.1, format);
        renderer.prepare_ui(&gpu.device, &gpu.queue, atlas, instances, size);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, clear);
        target.copy(&mut enc);
        renderer.submit(&gpu.queue, enc);
        target.read(&gpu.device)
    }

    fn render_via_caller_pass(
        gpu: &Gpu,
        renderer: &mut Renderer,
        atlas: &mut crate::text::Atlas,
        instances: &[Instance],
        size: (u32, u32),
        format: wgpu::TextureFormat,
        clear: [f32; 4],
    ) -> Vec<u8> {
        let target = Offscreen::with_format(&gpu.device, size.0, size.1, format);
        renderer.prepare_ui(&gpu.device, &gpu.queue, atlas, instances, size);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.encode_layers(&mut enc);
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("reference"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu_color(clear)), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            renderer.draw_range(&mut pass, format, 0..instances.len() as u32);
        }
        target.copy(&mut enc);
        renderer.submit(&gpu.queue, enc);
        target.read(&gpu.device)
    }

    #[test]
    fn matching_clear_skips_root_draw_with_zero_pixel_delta_in_srgb_and_linear() {
        let Some(gpu) = Gpu::test_headless() else { return };
        let size = (96u32, 80u32);
        fn view(_: &(), _: &mut Cx<()>) -> El {
            el().w_full().h_full().fill(opaque(0.75, 0.82, 0.90)).padding(10.0).child(
                col().w_full().gap(6.0)
                    .child(el().w_full().h(20.0).radius(6.0).fill(opaque(0.2, 0.4, 0.8)))
                    .child(el().w_full().h(18.0).fill(Color { r: 0.9, g: 0.2, b: 0.3, a: 0.5 })),
            )
        }

        for (format, srgb_blend) in [(OFFSCREEN_FORMAT, true), (OFFSCREEN_FORMAT_LINEAR, false)] {
            let mut rt = Runtime::new((), view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
            rt.set_srgb_blend(srgb_blend);
            rt.frame(0.0);
            let clear = rt.clear_color();
            let count = rt.instances.len() as u32;
            assert!(count >= 3, "scene must include root + children");

            let mut renderer = Renderer::new(&gpu.device, format);
            assert_eq!(renderer.srgb_blend(), srgb_blend);
            renderer.set_glyph_pack_telemetry(true);

            let skipped = render_pixels(&gpu, &mut renderer, &mut rt.text.atlas, &rt.instances, size, format, clear);
            let skipped_stats = renderer.take_glyph_pack_stats();
            assert_eq!(
                renderer.cleared_range(&wgpu::LoadOp::Clear(wgpu_color(clear)), format, 0..count),
                1..count,
                "exact clear match must skip instance 0 for {format:?}",
            );
            assert_eq!(skipped_stats.emitted_instances, u64::from(count - 1));

            let drawn_all = render_via_caller_pass(&gpu, &mut renderer, &mut rt.text.atlas, &rt.instances, size, format, clear);
            assert_eq!(renderer.take_glyph_pack_stats().emitted_instances, u64::from(count));
            assert_eq!(skipped, drawn_all, "zero pixel delta required for {format:?}");

            // Root-only frame emits zero draws on matching clear, one draw on mismatched clear.
            let root_only = [rt.instances[0]];
            let root_px = render_pixels(&gpu, &mut renderer, &mut rt.text.atlas, &root_only, size, format, clear);
            assert_eq!(renderer.take_glyph_pack_stats().emitted_draws, 0);

            let wrong_clear = [0.0, 0.0, 0.0, 1.0];
            assert_eq!(renderer.cleared_range(&wgpu::LoadOp::Clear(wgpu_color(wrong_clear)), format, 0..1), 0..1);
            let wrong_px = render_pixels(&gpu, &mut renderer, &mut rt.text.atlas, &root_only, size, format, wrong_clear);
            assert_eq!(renderer.take_glyph_pack_stats().emitted_draws, 1);
            assert_eq!(wrong_px, root_px);

            let opposite_clear = if srgb_blend {
                [0.75, 0.82, 0.90, 1.0]
            } else {
                [
                    crate::color::extended_srgb_encode(0.75),
                    crate::color::extended_srgb_encode(0.82),
                    crate::color::extended_srgb_encode(0.90),
                    1.0,
                ]
            };
            assert_eq!(
                renderer.cleared_range(&wgpu::LoadOp::Clear(wgpu_color(opposite_clear)), format, 0..1),
                0..1,
                "mismatched sRGB/linear clear must not skip",
            );
        }
    }

    #[test]
    fn runtime_fail_closed_cases_and_isolated_layer_passes_never_skip_ground() {
        let Some(gpu) = Gpu::test_headless() else { return };
        let size = (64u32, 64u32);
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);

        let check_not_skipped = |renderer: &mut Renderer, view: fn(&(), &mut Cx<()>) -> El, label: &str| -> Vec<Instance> {
            let mut rt = Runtime::new((), view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
            rt.frame(0.0);
            let clear = rt.clear_color();
            let count = rt.instances.len() as u32;
            assert!(count > 0, "{label}: expected at least one instance");
            renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
            assert_eq!(
                renderer.cleared_range(&wgpu::LoadOp::Clear(wgpu_color(clear)), OFFSCREEN_FORMAT, 0..count),
                0..count,
                "{label} must fail closed and draw instance 0",
            );
            rt.instances.clone()
        };

        check_not_skipped(&mut renderer, |_, _| el().w_full().h_full().radius(12.0).fill(opaque(0.2, 0.5, 0.8)), "rounded root");
        check_not_skipped(&mut renderer, |_, _| el().w_full().h_full().border(2.0, opaque(1.0, 0.0, 0.0)).fill(opaque(0.2, 0.5, 0.8)), "bordered root");
        check_not_skipped(&mut renderer, |_, _| el().w_full().h_full().fill(Color { r: 0.2, g: 0.5, b: 0.8, a: 0.5 }), "translucent root");

        let layer_root_instances = check_not_skipped(
            &mut renderer,
            |_, _| {
                el().w_full().h_full().opacity(0.85)
                    .child(el().w_full().h_full().fill(opaque(0.2, 0.5, 0.8)))
                    .child(el().w(20.0).h(20.0).fill(opaque(0.9, 0.1, 0.1)))
            },
            "isolated layer root",
        );
        assert_eq!(layer_root_instances[0].params[1], KIND_LAYER);

        fn layered_view(_: &(), _: &mut Cx<()>) -> El {
            el().w_full().h_full().fill(opaque(0.1, 0.1, 0.1)).child(
                el().w_full().h_full().opacity(0.5)
                    .child(el().w_full().h_full().fill(opaque(0.9, 0.2, 0.2)))
                    .child(el().w(24.0).h(24.0).fill(opaque(0.2, 0.9, 0.2))),
            )
        }
        let mut rt = Runtime::new((), layered_view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
        rt.frame(0.0);
        let clear = rt.clear_color();
        let px = render_pixels(&gpu, &mut renderer, &mut rt.text.atlas, &rt.instances, size, OFFSCREEN_FORMAT, clear);
        assert!(renderer.layer_stats().targets > 0, "expected isolated offscreen layer pass");
        let ref_px = render_via_caller_pass(&gpu, &mut renderer, &mut rt.text.atlas, &rt.instances, size, OFFSCREEN_FORMAT, clear);
        assert_eq!(px, ref_px, "isolated layer over cleared root must match reference pixels");
    }

    #[test]
    fn draw_over_backdrop_blur_and_partial_damage_preserve_exact_pixels() {
        let Some(gpu) = Gpu::test_headless() else { return };
        let size = (96u32, 64u32);
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let mut atlas = crate::text::Atlas::new();

        // 1. `draw_over` (`LoadOp::Load`) must NOT skip the root fill even when `ground` is valid.
        let red = [1.0, 0.0, 0.0, 1.0];
        let blue = [0.0, 0.0, 1.0, 1.0];
        let over_target = Offscreen::new(&gpu.device, size.0, size.1);
        let blue_root = [full_rect(size, blue)];
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &blue_root, size);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        {
            let _seed = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("seed-red"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &over_target.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu_color(red)), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
        }
        renderer.draw_over(&mut enc, &over_target.view);
        over_target.copy(&mut enc);
        renderer.submit(&gpu.queue, enc);
        assert!(
            over_target.read(&gpu.device).chunks_exact(4).all(|px| px == [0, 0, 255, 255]),
            "draw_over (LoadOp::Load) must paint the root fill over prior target contents",
        );

        // 2. `BackdropBlur` over an opaque cleared root skips instance 0 and matches full draw.
        fn blur_view(_: &(), _: &mut Cx<()>) -> El {
            el().w_full().h_full().fill(opaque(0.3, 0.5, 0.7))
                .child(el().w(36.0).h(24.0).fill(opaque(0.85, 0.2, 0.15)))
                .child(el().w(48.0).h(32.0).backdrop_blur(6.0).fill(Color { r: 1.0, g: 1.0, b: 1.0, a: 0.25 }))
        }
        let mut blur_rt = Runtime::new((), blur_view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
        blur_rt.frame(0.0);
        let blur_clear = blur_rt.clear_color();
        let blur_count = blur_rt.instances.len() as u32;
        let blur_target = Offscreen::new(&gpu.device, size.0, size.1);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut blur_rt.text.atlas, &blur_rt.instances, size);
        assert_eq!(
            renderer.cleared_range(&wgpu::LoadOp::Clear(wgpu_color(blur_clear)), OFFSCREEN_FORMAT, 0..blur_count),
            1..blur_count,
        );
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw_with(&mut enc, &blur_target.view, blur_clear, &mut |_, _| {});
        blur_target.copy(&mut enc);
        renderer.submit(&gpu.queue, enc);
        let blur_skipped = blur_target.read(&gpu.device);

        let blur_ref_target = Offscreen::new(&gpu.device, size.0, size.1);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.encode_layers(&mut enc);
        renderer.draw_target_range_with(
            &mut enc,
            &blur_ref_target.view,
            OFFSCREEN_FORMAT,
            wgpu::LoadOp::Clear(wgpu::Color::BLACK),
            0..blur_count,
            &mut |_, _| {},
        );
        blur_ref_target.copy(&mut enc);
        renderer.submit(&gpu.queue, enc);
        assert_eq!(blur_skipped, blur_ref_target.read(&gpu.device));

        // 3. Partial damage (`arm_damage` + `LoadOp::Load` retained redraw) repaints root ground cleanly.
        fn damage_view(show_card: &bool, _: &mut Cx<bool>) -> El {
            let mut root = el().w_full().h_full().fill(opaque(0.25, 0.6, 0.35));
            if *show_card {
                root = root.child(el().w(40.0).h(30.0).fill(opaque(0.9, 0.1, 0.1)));
            }
            root
        }
        let mut dmg_rt = Runtime::new(true, damage_view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
        dmg_rt.frame(0.0);
        let mut dmg_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let dmg_tex = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("ground-damage-target"),
            size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: OFFSCREEN_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let dmg_view = dmg_tex.create_view(&Default::default());
        let readback = rune_staging::Readback::new(&gpu.device, "ground-damage-rb", size.0, size.1, 4);

        let mut draw_dmg = |rt: &mut Runtime<bool>, rect: [u32; 4]| -> (Vec<u8>, Result<KeptDraw, &'static str>) {
            let clear = rt.clear_color();
            dmg_renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
            dmg_renderer.arm_damage(&gpu.device, &gpu.queue, &[rect], clear, size, OFFSCREEN_FORMAT, true);
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            assert!(dmg_renderer.draw_armed(&mut enc, &dmg_view));
            let drawn = dmg_renderer.damage_drawn();
            readback.copy_from(&mut enc, &dmg_tex);
            dmg_renderer.submit(&gpu.queue, enc);
            (readback.read(&gpu.device), drawn)
        };

        assert_eq!(draw_dmg(&mut dmg_rt, [0, 0, size.0, size.1]).1, Ok(KeptDraw::Whole));
        assert_eq!(draw_dmg(&mut dmg_rt, [0, 0, size.0, size.1]).1, Ok(KeptDraw::Whole));
        dmg_rt.update(|show, tx| {
            *show = false;
            tx.instant();
        });
        dmg_rt.frame(0.0);
        let (partial_px, partial_kind) = draw_dmg(&mut dmg_rt, [0, 0, 48, 36]);
        assert_eq!(partial_kind, Ok(KeptDraw::Partial));

        let mut fresh = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let full_px = render_pixels(&gpu, &mut fresh, &mut dmg_rt.text.atlas, &dmg_rt.instances, size, OFFSCREEN_FORMAT, dmg_rt.clear_color());
        assert_eq!(partial_px, full_px, "partial damage redraw must restore the root fill with zero delta");

        // 4. `draw_target_range_with` on a full-target rect followed by another rect matches reference.
        let bg = [0.2, 0.3, 0.4, 1.0];
        let fg = [0.8, 0.6, 0.1, 1.0];
        let pair = [
            full_rect(size, bg),
            Instance {
                rect: [12.0, 8.0, 32.0, 24.0],
                fill: fg,
                params: [0.0, KIND_RECT, 0.0, 1.0],
                clip: NO_CLIP,
                ..Instance::zeroed()
            },
        ];
        let t_with = Offscreen::new(&gpu.device, size.0, size.1);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &pair, size);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw_target_range_with(&mut enc, &t_with.view, OFFSCREEN_FORMAT, wgpu::LoadOp::Clear(wgpu_color(bg)), 0..2, &mut |_, _| {});
        t_with.copy(&mut enc);
        renderer.submit(&gpu.queue, enc);
        assert_eq!(t_with.read(&gpu.device), render_via_caller_pass(&gpu, &mut renderer, &mut atlas, &pair, size, OFFSCREEN_FORMAT, bg));
    }
}
