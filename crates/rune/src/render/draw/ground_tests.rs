use bytemuck::Zeroable as _;

use super::{
    GroundFill, PassTarget, clear_matches_ground, cleared_ground_range, format_matches_blend,
    ground_of,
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

fn wgpu_color(c: [f32; 4]) -> rune_gpu::Color {
    rune_gpu::Color { r: f64::from(c[0]), g: f64::from(c[1]), b: f64::from(c[2]), a: f64::from(c[3]) }
}

fn plain_target(format: rune_gpu::TextureFormat, viewport: (u32, u32)) -> PassTarget {
    PassTarget {
        renderer_format: format,
        pass_format: format,
        tex_format: format,
        viewport,
        tex_size: viewport,
        plain_tex: true,
    }
}

#[test]
fn ground_of_accepts_plain_opaque_full_target_rects() {
    let vp = (1179, 2556);
    let fill = [0.95468706, 0.95468706, 0.95468706, 1.0];

    assert_eq!(ground_of(Some(&full_rect(vp, fill)), vp, true), Some(GroundFill { fill, viewport: vp, srgb_blend: true }));
    assert_eq!(ground_of(Some(&full_rect(vp, fill)), vp, false), Some(GroundFill { fill, viewport: vp, srgb_blend: false }));

    let exact_clip = Instance { clip: [0.0, 0.0, vp.0 as f32, vp.1 as f32], ..full_rect(vp, fill) };
    assert_eq!(ground_of(Some(&exact_clip), vp, true), Some(GroundFill { fill, viewport: vp, srgb_blend: true }));

    let oversized = Instance {
        rect: [-8.0, -4.0, vp.0 as f32 + 16.0, vp.1 as f32 + 8.0],
        params: [0.0, KIND_RECT, 0.5, 1.0],
        ..full_rect(vp, fill)
    };
    assert_eq!(ground_of(Some(&oversized), vp, true), Some(GroundFill { fill, viewport: vp, srgb_blend: true }));

    let wide = [1.22, -0.04, 0.85, 1.0];
    assert_eq!(
        ground_of(Some(&full_rect((64, 64), wide)), (64, 64), false),
        Some(GroundFill { fill: wide, viewport: (64, 64), srgb_blend: false }),
    );
    assert_eq!(
        ground_of(Some(&full_rect((1, 1), [0.2, 0.4, 0.6, 1.0])), (1, 1), true),
        Some(GroundFill { fill: [0.2, 0.4, 0.6, 1.0], viewport: (1, 1), srgb_blend: true }),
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
    use rune_gpu::TextureFormat as F;

    let vp = (320, 240);
    let srgb_fill = [0.7353569, 0.7353569, 0.7353569, 1.0];
    let linear_fill = [0.5, 0.5, 0.5, 1.0];
    let srgb_ground = Some(GroundFill { fill: srgb_fill, viewport: vp, srgb_blend: true });
    let lin_ground = Some(GroundFill { fill: linear_fill, viewport: vp, srgb_blend: false });
    let clear_srgb = rune_gpu::LoadOp::Clear(wgpu_color(srgb_fill));
    let clear_lin = rune_gpu::LoadOp::Clear(wgpu_color(linear_fill));

    // Exact match on cleared whole passes skips index 0.
    assert_eq!(cleared_ground_range(srgb_ground, true, plain_target(F::Rgba8Unorm, vp), false, true, &clear_srgb, 0..12), 1..12);
    assert_eq!(cleared_ground_range(srgb_ground, true, plain_target(F::Bgra8Unorm, vp), false, true, &clear_srgb, 0..1), 1..1);
    assert_eq!(cleared_ground_range(lin_ground, false, plain_target(F::Rgba8UnormSrgb, vp), false, true, &clear_lin, 0..4), 1..4);
    assert_eq!(cleared_ground_range(lin_ground, false, plain_target(F::Bgra8UnormSrgb, vp), false, true, &clear_lin, 0..4), 1..4);
    assert_eq!(cleared_ground_range(lin_ground, false, plain_target(F::Rgba16Float, vp), false, true, &clear_lin, 0..4), 1..4);
    assert_eq!(cleared_ground_range(lin_ground, false, plain_target(F::Rgb10a2Unorm, vp), false, true, &clear_lin, 0..4), 1..4);

    // Wide-colour / 10-bit targets require linear light (`!srgb_blend`) strictly.
    assert!(!format_matches_blend(F::Rgba16Float, true));
    assert!(!format_matches_blend(F::Rgb10a2Unorm, true));
    assert!(format_matches_blend(F::Rgba16Float, false));
    assert!(format_matches_blend(F::Rgb10a2Unorm, false));
    assert_eq!(cleared_ground_range(srgb_ground, true, plain_target(F::Rgba16Float, vp), false, true, &clear_srgb, 0..4), 0..4);
    assert_eq!(cleared_ground_range(srgb_ground, true, plain_target(F::Rgb10a2Unorm, vp), false, true, &clear_srgb, 0..4), 0..4);

    // Exact bit equality distinguishes `+0.0` from `-0.0` (critical on `Rgba16Float`).
    let pos_zero = [0.0f32, 0.0, 0.0, 1.0];
    let neg_zero = [-0.0f32, 0.0, 0.0, 1.0];
    assert!(clear_matches_ground(wgpu_color(pos_zero), pos_zero));
    assert!(clear_matches_ground(wgpu_color(neg_zero), neg_zero));
    assert!(!clear_matches_ground(wgpu_color(neg_zero), pos_zero));
    assert!(!clear_matches_ground(wgpu_color(pos_zero), neg_zero));
    assert!(!clear_matches_ground(
        rune_gpu::Color { r: f64::NAN, g: 0.0, b: 0.0, a: 1.0 },
        [f32::NAN, 0.0, 0.0, 1.0],
    ));
    let pos_ground = Some(GroundFill { fill: pos_zero, viewport: vp, srgb_blend: false });
    let neg_ground = Some(GroundFill { fill: neg_zero, viewport: vp, srgb_blend: false });
    assert_eq!(
        cleared_ground_range(pos_ground, false, plain_target(F::Rgba16Float, vp), false, true, &rune_gpu::LoadOp::Clear(wgpu_color(neg_zero)), 0..4),
        0..4,
    );
    assert_eq!(
        cleared_ground_range(neg_ground, false, plain_target(F::Rgba16Float, vp), false, true, &rune_gpu::LoadOp::Clear(wgpu_color(neg_zero)), 0..4),
        1..4,
    );

    // Partial damage / retained load (`LoadOp::Load`) never skips.
    assert_eq!(cleared_ground_range(srgb_ground, true, plain_target(F::Rgba8Unorm, vp), false, true, &rune_gpu::LoadOp::Load, 0..12), 0..12);

    // Mismatched clear colour (1 ULP delta, transparent, linear-vs-sRGB, NaN) never skips.
    let one_ulp = [f32::from_bits(srgb_fill[0].to_bits() + 1), srgb_fill[1], srgb_fill[2], 1.0];
    for bad_clear in [
        wgpu_color(one_ulp),
        wgpu_color(linear_fill),
        rune_gpu::Color::TRANSPARENT,
        rune_gpu::Color::BLACK,
        rune_gpu::Color { r: f64::NAN, g: 0.0, b: 0.0, a: 1.0 },
    ] {
        assert!(!clear_matches_ground(bad_clear, srgb_fill));
        let load = rune_gpu::LoadOp::Clear(bad_clear);
        assert_eq!(cleared_ground_range(srgb_ground, true, plain_target(F::Rgba8Unorm, vp), false, true, &load, 0..12), 0..12);
    }

    // `srgb_blend` mismatch against prepared ground or target format never skips.
    assert!(!format_matches_blend(F::Rgba8Unorm, false));
    assert!(!format_matches_blend(F::Bgra8Unorm, false));
    assert!(!format_matches_blend(F::Rgba8UnormSrgb, true));
    assert!(!format_matches_blend(F::Bgra8UnormSrgb, true));
    assert!(!format_matches_blend(F::R8Unorm, true));
    assert_eq!(cleared_ground_range(srgb_ground, false, plain_target(F::Rgba8UnormSrgb, vp), false, true, &clear_srgb, 0..5), 0..5);
    assert_eq!(cleared_ground_range(lin_ground, false, plain_target(F::Rgba8Unorm, vp), false, true, &clear_lin, 0..5), 0..5);
    assert_eq!(cleared_ground_range(srgb_ground, true, plain_target(F::Rgba8UnormSrgb, vp), false, true, &clear_srgb, 0..5), 0..5);

    // Sub-viewport / target dimension / target format / non-plain texture mismatches fail closed.
    let base_target = plain_target(F::Rgba8Unorm, vp);
    for bad_target in [
        PassTarget { tex_size: (400, 300), ..base_target },
        PassTarget { tex_size: (200, 160), ..base_target },
        PassTarget { viewport: (320, 200), tex_size: (320, 200), ..base_target },
        PassTarget { viewport: (0, 240), tex_size: (0, 240), ..base_target },
        PassTarget { plain_tex: false, ..base_target },
        PassTarget { pass_format: F::Bgra8Unorm, tex_format: F::Bgra8Unorm, ..base_target },
        PassTarget { tex_format: F::Bgra8Unorm, ..base_target },
    ] {
        assert_eq!(
            cleared_ground_range(srgb_ground, true, bad_target, false, true, &clear_srgb, 0..5),
            0..5,
            "mismatched target {bad_target:?} must fail closed",
        );
    }

    // sRGB-suffix texture/pass mismatches fail closed (`wgpu::TextureView` does not expose view format).
    let srgb_tex_as_unorm = PassTarget {
        renderer_format: F::Bgra8Unorm,
        pass_format: F::Bgra8Unorm,
        tex_format: F::Bgra8UnormSrgb,
        viewport: vp,
        tex_size: vp,
        plain_tex: true,
    };
    assert_eq!(cleared_ground_range(srgb_ground, true, srgb_tex_as_unorm, false, true, &clear_srgb, 0..5), 0..5);
    let unorm_tex_as_srgb = PassTarget {
        renderer_format: F::Bgra8UnormSrgb,
        pass_format: F::Bgra8UnormSrgb,
        tex_format: F::Bgra8Unorm,
        viewport: vp,
        tex_size: vp,
        plain_tex: true,
    };
    assert_eq!(cleared_ground_range(lin_ground, false, unorm_tex_as_srgb, false, true, &clear_lin, 0..5), 0..5);

    // Active native surfaces, non-"vs" entry, sub-ranges starting > 0, empty range, or missing ground never skip.
    assert_eq!(cleared_ground_range(srgb_ground, true, base_target, true, true, &clear_srgb, 0..5), 0..5);
    assert_eq!(cleared_ground_range(srgb_ground, true, base_target, false, false, &clear_srgb, 0..5), 0..5);
    assert_eq!(cleared_ground_range(srgb_ground, true, base_target, false, true, &clear_srgb, 1..5), 1..5);
    assert_eq!(cleared_ground_range(srgb_ground, true, base_target, false, true, &clear_srgb, 0..0), 0..0);
    assert_eq!(cleared_ground_range(None, true, base_target, false, true, &clear_srgb, 0..5), 0..5);
}

#[cfg(not(target_arch = "wasm32"))]
mod gpu_tests {
    use super::{full_rect, wgpu_color};
    use crate::render::{
        Gpu, Instance, KIND_RECT, KeptDraw, NO_CLIP, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR,
        Offscreen, Renderer,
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
        format: rune_gpu::TextureFormat,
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
        format: rune_gpu::TextureFormat,
        clear: [f32; 4],
    ) -> Vec<u8> {
        let target = Offscreen::with_format(&gpu.device, size.0, size.1, format);
        renderer.prepare_ui(&gpu.device, &gpu.queue, atlas, instances, size);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.encode_layers(&mut enc);
        {
            let mut pass = enc.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: Some("reference"),
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &target.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(wgpu_color(clear)), store: rune_gpu::StoreOp::Store },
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
        use rune_gpu::TextureFormat as F;

        let Some(gpu) = Gpu::test_headless() else { return };
        let size = (96u32, 80u32);
        fn view(_: &(), _: &mut Cx<()>) -> El {
            el().w_full().h_full().fill(opaque(0.75, 0.82, 0.90)).padding(10.0).child(
                col().w_full().gap(6.0)
                    .child(el().w_full().h(20.0).radius(6.0).fill(opaque(0.2, 0.4, 0.8)))
                    .child(el().w_full().h(18.0).fill(Color { r: 0.9, g: 0.2, b: 0.3, a: 0.5 })),
            )
        }

        for (format, srgb_blend) in [
            (OFFSCREEN_FORMAT, true),
            (OFFSCREEN_FORMAT_LINEAR, false),
            (F::Bgra8Unorm, true),
            (F::Bgra8UnormSrgb, false),
            (F::Rgba16Float, false),
            (F::Rgb10a2Unorm, false),
        ] {
            let mut rt = Runtime::new((), view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
            rt.set_srgb_blend(srgb_blend);
            rt.frame(0.0);
            let clear = rt.clear_color();
            let count = rt.instances.len() as u32;
            assert!(count >= 3, "scene must include root + children");

            let mut renderer = Renderer::new(&gpu.device, format);
            assert_eq!(renderer.srgb_blend(), srgb_blend);
            renderer.set_glyph_pack_telemetry(true);
            let check_target = Offscreen::with_format(&gpu.device, size.0, size.1, format);
            let expected_bytes = (size.0 * size.1 * format.block_copy_size(None).unwrap()) as usize;

            let skipped = render_pixels(&gpu, &mut renderer, &mut rt.text.atlas, &rt.instances, size, format, clear);
            let skipped_stats = renderer.take_glyph_pack_stats();
            assert_eq!(skipped.len(), expected_bytes, "raw target byte count for {format:?}");
            assert_eq!(
                renderer.cleared_range(&check_target.view, &rune_gpu::LoadOp::Clear(wgpu_color(clear)), format, 0..count),
                1..count,
                "exact clear match must skip instance 0 for {format:?}",
            );
            assert_eq!(skipped_stats.emitted_instances, u64::from(count - 1));

            let drawn_all = render_via_caller_pass(&gpu, &mut renderer, &mut rt.text.atlas, &rt.instances, size, format, clear);
            assert_eq!(renderer.take_glyph_pack_stats().emitted_instances, u64::from(count));
            assert_eq!(skipped, drawn_all, "zero raw target-byte delta required for {format:?}");

            // Root-only frame emits zero draws on matching clear, one draw on mismatched clear.
            let root_only = [rt.instances[0]];
            let root_px = render_pixels(&gpu, &mut renderer, &mut rt.text.atlas, &root_only, size, format, clear);
            assert_eq!(renderer.take_glyph_pack_stats().emitted_draws, 0);

            let wrong_clear = [0.0, 0.0, 0.0, 1.0];
            assert_eq!(renderer.cleared_range(&check_target.view, &rune_gpu::LoadOp::Clear(wgpu_color(wrong_clear)), format, 0..1), 0..1);
            let wrong_px = render_pixels(&gpu, &mut renderer, &mut rt.text.atlas, &root_only, size, format, wrong_clear);
            assert_eq!(renderer.take_glyph_pack_stats().emitted_draws, 1);
            assert_eq!(wrong_px, root_px, "root-only raw target bytes must match for {format:?}");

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
                renderer.cleared_range(&check_target.view, &rune_gpu::LoadOp::Clear(wgpu_color(opposite_clear)), format, 0..1),
                0..1,
                "mismatched sRGB/linear clear must not skip for {format:?}",
            );
        }
    }

    #[test]
    fn quantization_boundaries_signed_zero_and_target_guards_preserve_exact_bytes() {
        use rune_gpu::TextureFormat as F;

        let Some(gpu) = Gpu::test_headless() else { return };
        let size = (32u32, 24u32);
        let mut atlas = crate::text::Atlas::new();

        // 1. Raw target-byte parity at 8-bit UNORM, 8-bit sRGB, 10-bit UNORM, and Rgba16Float quantization boundaries.
        let unorm_fills: &[[f32; 4]] = &[
            [0.0, 1.0 / 255.0, 254.0 / 255.0, 1.0],
            [0.5, 127.0 / 255.0, 128.0 / 255.0, 1.0],
            [127.49 / 255.0, 127.51 / 255.0, 0.51 / 255.0, 1.0],
        ];
        let srgb_fills: &[[f32; 4]] = &[
            [0.0, 0.0031308, 0.212, 1.0],
            [0.216, 0.75, 0.99, 1.0],
            [0.001, 0.18, 0.92, 1.0],
        ];
        let rgb10_fills: &[[f32; 4]] = &[
            [0.0, 1.0 / 1023.0, 1022.0 / 1023.0, 1.0],
            [0.5, 511.0 / 1023.0, 512.0 / 1023.0, 1.0],
            [511.49 / 1023.0, 511.51 / 1023.0, 0.51 / 1023.0, 1.0],
        ];
        let f16_fills: &[[f32; 4]] = &[
            [1.25, -0.0625, 0.5, 1.0],
            [1.0 / 16384.0, 0.1, 0.33333334, 1.0],
        ];

        for (format, fills) in [
            (F::Rgba8Unorm, unorm_fills),
            (F::Bgra8Unorm, unorm_fills),
            (F::Rgba8UnormSrgb, srgb_fills),
            (F::Bgra8UnormSrgb, srgb_fills),
            (F::Rgb10a2Unorm, rgb10_fills),
            (F::Rgba16Float, f16_fills),
        ] {
            let mut renderer = Renderer::new(&gpu.device, format);
            renderer.set_glyph_pack_telemetry(true);
            let probe = Offscreen::with_format(&gpu.device, size.0, size.1, format);
            for &fill in fills {
                let root = [full_rect(size, fill)];
                let skipped = render_pixels(&gpu, &mut renderer, &mut atlas, &root, size, format, fill);
                assert_eq!(renderer.take_glyph_pack_stats().emitted_draws, 0, "format={format:?} fill={fill:?}");
                assert_eq!(renderer.cleared_range(&probe.view, &rune_gpu::LoadOp::Clear(wgpu_color(fill)), format, 0..1), 1..1);

                let mismatch = if fill[0] == 0.0 { [1.0, 1.0, 1.0, 1.0] } else { [0.0, 0.0, 0.0, 1.0] };
                let drawn = render_pixels(&gpu, &mut renderer, &mut atlas, &root, size, format, mismatch);
                assert_eq!(renderer.take_glyph_pack_stats().emitted_draws, 1, "format={format:?} fill={fill:?}");
                assert_eq!(skipped, drawn, "raw target-byte quantization parity failed for {format:?} fill={fill:?}");
            }
        }

        // 2. Signed zero (`+0.0` vs `-0.0`) and `srgb_blend` override fail closed on `Rgba16Float`.
        let mut r16 = Renderer::new(&gpu.device, F::Rgba16Float);
        r16.set_glyph_pack_telemetry(true);
        let probe16 = Offscreen::with_format(&gpu.device, size.0, size.1, F::Rgba16Float);
        let pos_zero = [0.0f32, 0.0, 0.0, 1.0];
        let neg_zero = [-0.0f32, 0.0, 0.0, 1.0];
        let pos_root = [full_rect(size, pos_zero)];
        let px_pos = render_pixels(&gpu, &mut r16, &mut atlas, &pos_root, size, F::Rgba16Float, neg_zero);
        assert_eq!(r16.take_glyph_pack_stats().emitted_draws, 1, "-0.0 clear must not skip +0.0 root on Rgba16Float");
        assert_eq!(r16.cleared_range(&probe16.view, &rune_gpu::LoadOp::Clear(wgpu_color(neg_zero)), F::Rgba16Float, 0..1), 0..1);
        assert_eq!(u16::from_le_bytes([px_pos[0], px_pos[1]]), 0x0000, "drawn +0.0 root must store +0.0 f16 bits");

        r16.set_srgb_blend(true);
        r16.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &pos_root, size);
        assert_eq!(r16.cleared_range(&probe16.view, &rune_gpu::LoadOp::Clear(wgpu_color(pos_zero)), F::Rgba16Float, 0..1), 0..1);

        // 3. Sub-viewport / mismatched target dimensions / mismatched offscreen format fail closed.
        let bg = [0.2, 0.4, 0.6, 1.0];
        let pair = [
            full_rect(size, bg),
            Instance {
                rect: [4.0, 4.0, 12.0, 10.0],
                fill: [0.9, 0.2, 0.1, 1.0],
                params: [0.0, KIND_RECT, 0.0, 1.0],
                clip: NO_CLIP,
                ..Instance::zeroed()
            },
        ];
        let mut r = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        r.set_glyph_pack_telemetry(true);
        r.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &pair, size);

        for bad_size in [(48u32, 36u32), (20u32, 16u32)] {
            let t = Offscreen::with_format(&gpu.device, bad_size.0, bad_size.1, OFFSCREEN_FORMAT);
            assert_eq!(
                r.cleared_range(&t.view, &rune_gpu::LoadOp::Clear(wgpu_color(bg)), OFFSCREEN_FORMAT, 0..2),
                0..2,
                "target size {bad_size:?} != viewport {size:?} must fail closed",
            );
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            r.draw(&mut enc, &t.view, bg);
            r.submit(&gpu.queue, enc);
            assert_eq!(r.take_glyph_pack_stats().emitted_instances, 2, "sub-viewport pass must draw root for {bad_size:?}");
        }

        r.add_format(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
        let lin_target = Offscreen::with_format(&gpu.device, size.0, size.1, OFFSCREEN_FORMAT_LINEAR);
        assert_eq!(r.cleared_range(&lin_target.view, &rune_gpu::LoadOp::Clear(wgpu_color(bg)), OFFSCREEN_FORMAT_LINEAR, 0..2), 0..2);

        let bgra_target = Offscreen::with_format(&gpu.device, size.0, size.1, F::Bgra8Unorm);
        assert_eq!(r.cleared_range(&bgra_target.view, &rune_gpu::LoadOp::Clear(wgpu_color(bg)), OFFSCREEN_FORMAT, 0..2), 0..2);

        // 4. Default `Bgra8UnormSrgb` view (and sRGB-twin texture/pass mismatch) passed as `Bgra8Unorm` fails closed.
        let mut r_bgra = Renderer::new(&gpu.device, F::Bgra8Unorm);
        r_bgra.set_glyph_pack_telemetry(true);
        r_bgra.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &pair, size);
        let srgb_tex = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("ground-srgb-mismatch"),
            size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: F::Bgra8UnormSrgb,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
            view_formats: &[F::Bgra8Unorm],
        });
        let default_srgb_view = srgb_tex.create_view(&Default::default());
        assert_eq!(
            r_bgra.cleared_range(&default_srgb_view, &rune_gpu::LoadOp::Clear(wgpu_color(bg)), F::Bgra8Unorm, 0..2),
            0..2,
            "default Bgra8UnormSrgb view passed as Bgra8Unorm must not skip",
        );
        let twin_view = srgb_tex.create_view(&rune_gpu::TextureViewDescriptor {
            format: Some(F::Bgra8Unorm),
            ..Default::default()
        });
        assert_eq!(r_bgra.cleared_range(&twin_view, &rune_gpu::LoadOp::Clear(wgpu_color(bg)), F::Bgra8Unorm, 0..2), 0..2);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        r_bgra.draw(&mut enc, &twin_view, bg);
        r_bgra.submit(&gpu.queue, enc);
        assert_eq!(r_bgra.take_glyph_pack_stats().emitted_instances, 2);
    }

    #[test]
    fn runtime_fail_closed_cases_and_isolated_layer_passes_never_skip_ground() {
        let Some(gpu) = Gpu::test_headless() else { return };
        let size = (64u32, 64u32);
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let target = Offscreen::new(&gpu.device, size.0, size.1);

        let check_not_skipped = |renderer: &mut Renderer, view: fn(&(), &mut Cx<()>) -> El, label: &str| -> Vec<Instance> {
            let mut rt = Runtime::new((), view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
            rt.frame(0.0);
            let clear = rt.clear_color();
            let count = rt.instances.len() as u32;
            assert!(count > 0, "{label}: expected at least one instance");
            renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
            assert_eq!(
                renderer.cleared_range(&target.view, &rune_gpu::LoadOp::Clear(wgpu_color(clear)), OFFSCREEN_FORMAT, 0..count),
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
        assert_eq!(layer_root_instances[0].kind(), Some(crate::render::Kind::Layer));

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
            let _seed = enc.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: Some("seed-red"),
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &over_target.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(wgpu_color(red)), store: rune_gpu::StoreOp::Store },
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
            renderer.cleared_range(&blur_target.view, &rune_gpu::LoadOp::Clear(wgpu_color(blur_clear)), OFFSCREEN_FORMAT, 0..blur_count),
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
            rune_gpu::LoadOp::Clear(rune_gpu::Color::BLACK),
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
        let dmg_tex = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("ground-damage-target"),
            size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: OFFSCREEN_FORMAT,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_DST | rune_gpu::TextureUsages::COPY_SRC,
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
        let clear = dmg_rt.clear_color();
        let full_px = render_pixels(&gpu, &mut fresh, &mut dmg_rt.text.atlas, &dmg_rt.instances, size, OFFSCREEN_FORMAT, clear);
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
        renderer.draw_target_range_with(&mut enc, &t_with.view, OFFSCREEN_FORMAT, rune_gpu::LoadOp::Clear(wgpu_color(bg)), 0..2, &mut |_, _| {});
        t_with.copy(&mut enc);
        renderer.submit(&gpu.queue, enc);
        assert_eq!(t_with.read(&gpu.device), render_via_caller_pass(&gpu, &mut renderer, &mut atlas, &pair, size, OFFSCREEN_FORMAT, bg));
    }
}
