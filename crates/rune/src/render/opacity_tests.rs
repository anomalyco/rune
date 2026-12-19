//! Regression tests proving layer opacity flattening (`end_layer`) scales only colour/opacity
//! fields on every `Kind`, leaving non-colour payloads (wrapped image placement rects in `border`,
//! Windfoil outline glyph records in `border`, effect marks, layer pivots, etc.) intact.

use super::instance::OpacityFields;
use super::{
    Gpu, Instance, Kind, LayerSpec, NO_CLIP, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen,
    Renderer, cpu_boot, end_layer,
};

#[test]
fn faded_wrapped_and_tiled_images_keep_exact_placement_in_end_layer_and_cpu_boot() {
    use crate::el::{El, el, row};
    use crate::pixels::Pixels;
    use crate::runtime::{Cx, Env, Runtime};
    use crate::{ImageFilter, PixelsWrap};

    let (w, h) = (96u32, 24u32);
    // 4x4 asymmetric tile: every (x, y) has a distinct (R, G) colour so any shift or shrink
    // changes pixels immediately.
    let tile = Pixels::new();
    let mut rgba = Vec::with_capacity(4 * 4 * 4);
    for y in 0..4u8 {
        for x in 0..4u8 {
            rgba.extend_from_slice(&[x * 75 + 20, y * 75 + 20, 40, 255]);
        }
    }
    tile.set(4, 4, rgba);

    // Four lone wrapped/tiled elements, each inside its own single-child opacity layer so
    // `end_layer` folds the layer opacity directly onto the single `KIND_IMAGE` instance.
    fn view(s: &(Pixels, f32), _: &mut Cx<(Pixels, f32)>) -> El {
        let (px, opacity) = s;
        let wrap_box = |inner: El| el().size(24.0, 24.0).layer_opacity(*opacity).child(inner);
        row()
            .child(wrap_box(el().size(24.0, 24.0).pixels_tile(px, [8.0, 8.0]).image_filter(ImageFilter::Nearest)))
            .child(wrap_box(el().size(24.0, 24.0).pixels_wrap(px, [8.0, 8.0, 8.0, 8.0], PixelsWrap::Repeat).image_filter(ImageFilter::Nearest)))
            .child(wrap_box(el().size(24.0, 24.0).pixels_wrap(px, [8.0, 8.0, 8.0, 8.0], PixelsWrap::Mirror).image_filter(ImageFilter::Nearest)))
            .child(wrap_box(el().size(24.0, 24.0).pixels_wrap(px, [8.0, 8.0, 8.0, 8.0], PixelsWrap::Extend).image_filter(ImageFilter::Nearest)))
    }

    let mut rt_full = Runtime::new((tile.clone(), 1.0), view, (w as f32, h as f32), Env::new(true, 1.0));
    rt_full.frame(0.0);
    let mut rt_half = Runtime::new((tile.clone(), 0.5), view, (w as f32, h as f32), Env::new(true, 1.0));
    rt_half.frame(0.0);

    // Every single-child opacity layer must flatten via `end_layer` with no `KIND_LAYER` left.
    assert!(rt_half.instances.iter().all(|i| i.kind() != Some(crate::render::Kind::Layer)), "single-child layers must flatten");
    let full_imgs: Vec<_> = rt_full.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Image)).collect();
    let half_imgs: Vec<_> = rt_half.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Image)).collect();
    assert_eq!(full_imgs.len(), 4);
    assert_eq!(half_imgs.len(), 4);
    for (idx, (a, b)) in full_imgs.iter().zip(&half_imgs).enumerate() {
        assert_eq!(b.border, a.border, "panel {idx}: end_layer corrupted wrapped image border rect");
        assert_eq!(b.params[3], a.params[3], "panel {idx}: end_layer corrupted wrapped image mode");
        assert!((b.fill[3] - a.fill[3] * 0.5).abs() < 1e-6, "panel {idx}: fill.a must scale by 0.5");
    }

    let Some(gpu) = Gpu::test_headless() else { return };
    let clear = [0.0; 4];

    for format in [OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR] {
        let draw_rt = |rt: &mut Runtime<(Pixels, f32)>| -> Vec<u8> {
            let mut r = Renderer::new(&gpu.device, format);
            r.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (w, h));
            r.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
            let target = Offscreen::with_format(&gpu.device, w, h, format);
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            r.draw(&mut enc, &target.view, clear);
            target.copy(&mut enc);
            r.submit(&gpu.queue, enc);
            target.read(&gpu.device)
        };
        let px_full = draw_rt(&mut rt_full);
        let px_half = draw_rt(&mut rt_half);

        // Over a transparent clear, fading by 0.5 must scale pixel intensity/alpha only; placement
        // must stay identical to the pixel across Repeat, Mirror, Extend, and pixels_tile.
        let srgb_blend = format == OFFSCREEN_FORMAT;
        for y in 0..h {
            for x in 0..w {
                let at = ((y * w + x) * 4) as usize;
                let a = &px_full[at..at + 4];
                let b = &px_half[at..at + 4];
                let want_a = ((a[3] as f32) * 0.5).round() as u8;
                assert!(b[3].abs_diff(want_a) <= 2, "{format:?} ({x},{y}) alpha: got {} want {want_a}", b[3]);
                for c in 0..3 {
                    let want = if srgb_blend {
                        ((a[c] as f32) * 0.5).round() as u8
                    } else {
                        let lin = crate::color::srgb_decode(a[c] as f32 / 255.0) * 0.5;
                        (crate::color::srgb_encode(lin) * 255.0).round() as u8
                    };
                    assert!(
                        b[c].abs_diff(want) <= 2,
                        "{format:?} ({x},{y}) ch {c}: full={a:?} half={b:?} want={want}",
                    );
                }
            }
        }
    }

    // CPU boot painter parity on the flattened 0.5-opacity wrapped/tiled scene.
    let scene = cpu_boot::Scene::new(&rt_half.instances, &rt_half.text.atlas, &rt_half.images, (w, h), clear)
        .srgb_blend(true).spatial_nodes(rt_half.spatial_nodes());
    let mut cpu_px = vec![0u8; (w * h * 4) as usize];
    cpu_boot::paint(&scene, &mut cpu_boot::Target::new(&mut cpu_px, w, h), 1).expect("cpu_boot paints");

    let bgra = rune_gpu::TextureFormat::Bgra8Unorm;
    let mut r_bgra = Renderer::new(&gpu.device, bgra);
    r_bgra.upload_images(&gpu.device, &gpu.queue, &mut rt_half.images);
    r_bgra.prepare(&gpu.device, &gpu.queue, &mut rt_half.text.atlas, &rt_half.instances, (w, h));
    let target = Offscreen::with_format(&gpu.device, w, h, bgra);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    r_bgra.draw(&mut enc, &target.view, clear);
    target.copy(&mut enc);
    r_bgra.submit(&gpu.queue, enc);
    let gpu_px = target.read(&gpu.device);
    let d = cpu_boot::drift(
        cpu_boot::Pixels::bgra(&cpu_px, w, h, w as usize * 4),
        cpu_boot::Pixels::bgra(&gpu_px, w, h, w as usize * 4),
    );
    assert_eq!(d.over_two, 0, "faded wrapped image CPU/GPU drift: {d:?}");
    assert!(d.max <= 1, "faded wrapped image CPU/GPU max diff > 1: {d:?}");
}

#[test]
fn every_kind_declares_opacity_fields_and_end_layer_preserves_non_colour_payloads() {
    // Exhaustive contract table: adding a new `Kind` variant causes a compile error here and in
    // `Kind::opacity_fields` until its colour/opacity fields are explicitly declared.
    let expected = |kind: Kind| -> OpacityFields {
        match kind {
            Kind::Rect => OpacityFields { fill: true, border: true, uv: false, params_w: true },
            Kind::Gradient => OpacityFields { fill: true, border: true, uv: true, params_w: true },
            Kind::Dashed | Kind::Radial => OpacityFields { fill: true, border: true, uv: false, params_w: false },
            Kind::Shadow
            | Kind::Glyph
            | Kind::Inset
            | Kind::Segment
            | Kind::Triangle
            | Kind::Image
            | Kind::Layer
            | Kind::BackdropBlur => OpacityFields { fill: true, border: false, uv: false, params_w: false },
            Kind::LayerEnd | Kind::Effect => OpacityFields { fill: false, border: false, uv: false, params_w: false },
        }
    };

    assert_eq!(Kind::from_u8(Kind::COUNT as u8), None, "Kind::COUNT must match the enum");
    for raw in 0..Kind::COUNT as u8 {
        let kind = Kind::from_u8(raw).expect("every discriminant in 0..Kind::COUNT is valid");
        let fields = kind.opacity_fields();
        assert_eq!(fields, expected(kind), "opacity_fields mismatch for {kind:?}");

        let canary = Instance {
            rect: [10.0, 20.0, 30.0, 40.0],
            radii: [4.0, 5.0, 6.0, 7.0],
            fill: [0.2, 0.4, 0.6, 0.8],
            border: [4172.0, 128.0, 64.0, 48.0],
            // Plain `Kind::Layer` uses `params[3] = 0.0`; `3.0` is `LAYER_AFFINE_PARAM`,
            // whose `fill[0]` carries the hardware-bilinear flag rather than colour.
            params: [2.0, kind.as_f32(), 5.0, if kind == Kind::Layer { 0.0 } else { 3.0 }],
            uv: [16.0, 24.0, 32.0, 40.0],
            clip: NO_CLIP,
            fade: [0; 4],
        };
        let alpha = 0.5f32;
        let mut scaled = canary;
        scaled.scale_opacity(alpha);

        assert_eq!(scaled.rect, canary.rect, "{kind:?}: rect must never scale");
        assert_eq!(scaled.radii, canary.radii, "{kind:?}: radii must never scale");
        assert_eq!(scaled.params[0], canary.params[0], "{kind:?}: params[0] must never scale");
        assert_eq!(scaled.params[1], canary.params[1], "{kind:?}: kind must never scale");
        assert_eq!(scaled.params[2], canary.params[2], "{kind:?}: params[2] must never scale");
        let want_fill = if fields.fill { canary.fill.map(|v| v * alpha) } else { canary.fill };
        let want_border = if fields.border { canary.border.map(|v| v * alpha) } else { canary.border };
        let want_uv = if fields.uv { canary.uv.map(|v| v * alpha) } else { canary.uv };
        let want_pw = if fields.params_w { canary.params[3] * alpha } else { canary.params[3] };
        assert_eq!(scaled.fill, want_fill, "{kind:?}: fill mismatch");
        assert_eq!(scaled.border, want_border, "{kind:?}: border mismatch");
        assert_eq!(scaled.uv, want_uv, "{kind:?}: uv mismatch");
        assert_eq!(scaled.params[3], want_pw, "{kind:?}: params[3] mismatch");

        // Also check `end_layer` on every single-primitive scope.
        let mut list = vec![
            Instance::begin_layer(canary.rect, NO_CLIP, LayerSpec { opacity: alpha, ..Default::default() }),
            canary,
        ];
        let mut marks = Vec::new();
        end_layer(&mut list, &mut [], &mut marks, 0, 0);
        if matches!(kind, Kind::Effect | Kind::BackdropBlur) {
            // Faded effect slots and backdrop blurs stay inside isolated layers.
            assert_eq!(list.len(), 3, "{kind:?} must keep an isolated layer when opacity < 1");
            assert_eq!(bytemuck::bytes_of(&list[1]), bytemuck::bytes_of(&canary), "{kind:?} inside isolated layer must stay unmodified");
        } else {
            assert_eq!(list.len(), 1, "{kind:?} must flatten cleanly via end_layer");
            assert_eq!(bytemuck::bytes_of(&list[0]), bytemuck::bytes_of(&scaled), "{kind:?}: end_layer must match Instance::scale_opacity");
        }
    }

    // Faded single video surface folds cleanly through `end_layer` without corrupting geometry.
    #[cfg(feature = "media")]
    {
        let mut video_list = vec![Instance::begin_layer(
            [0.0, 0.0, 160.0, 90.0],
            [4.0, 6.0, 156.0, 84.0],
            LayerSpec { opacity: 0.5, ..Default::default() },
        )];
        let mut surfaces = [crate::native_surface::SurfaceDraw {
            surface: crate::NativeSurface::new(),
            rect: [10.0, 12.0, 140.0, 70.0],
            radii: [8.0; 4],
            fit: crate::SurfaceFit::Fit,
            place: crate::SurfacePlace::CENTRED,
            filter: crate::ImageFilter::Linear,
            clip: NO_CLIP,
            fade: [0; 4],
            opacity: 0.8,
            before_instance: 1,
        }];
        let mut marks = Vec::new();
        end_layer(&mut video_list, &mut surfaces, &mut marks, 0, 0);
        assert!(video_list.is_empty(), "single-surface layer header must fold away");
        assert!((surfaces[0].opacity - 0.4).abs() < 1e-6, "video surface opacity must multiply by 0.5");
        assert_eq!(surfaces[0].before_instance, 0);
        assert_eq!(surfaces[0].rect, [10.0, 12.0, 140.0, 70.0]);
        assert_eq!(surfaces[0].clip, [4.0, 6.0, 156.0, 84.0]);
    }
}

#[test]
fn rgba16float_linear_pipeline_preserves_display_p3_channels_unclamped() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let p3_red = crate::Color::p3(1.0, 0.0, 0.0);
    let p3_green = crate::Color::p3(0.0, 1.0, 0.0);
    let (w, h) = (32u32, 16u32);
    let mut rt = crate::Runtime::new(
        (p3_red, p3_green),
        |&(red, green), _| {
            crate::row()
                .size(32.0, 16.0)
                .fill(crate::Color::BLACK)
                .child(crate::el().size(16.0, 16.0).fill(red))
                .child(crate::el().size(16.0, 16.0).opacity(0.5).fill(green))
        },
        (w as f32, h as f32),
        crate::Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    rt.frame(0.0);

    let format = rune_gpu::TextureFormat::Rgba16Float;
    let mut renderer = Renderer::new(&gpu.device, format);
    assert!(!renderer.srgb_blend(), "Rgba16Float defaults to linear blending");
    let target = Offscreen::with_format(&gpu.device, w, h, format);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let bytes = target.read(&gpu.device);
    assert_eq!(bytes.len(), (w * h * 8) as usize);

    let sample = |x: u32, y: u32| -> [f32; 4] {
        let at = ((y * w + x) * 8) as usize;
        [
            rune_paint::f16_bits_to_f32(u16::from_le_bytes([bytes[at], bytes[at + 1]])),
            rune_paint::f16_bits_to_f32(u16::from_le_bytes([bytes[at + 2], bytes[at + 3]])),
            rune_paint::f16_bits_to_f32(u16::from_le_bytes([bytes[at + 4], bytes[at + 5]])),
            rune_paint::f16_bits_to_f32(u16::from_le_bytes([bytes[at + 6], bytes[at + 7]])),
        ]
    };

    let red_px = sample(8, 8);
    assert!((red_px[0] - p3_red.r).abs() < 0.005, "P3 red r unclamped: {red_px:?} vs {p3_red:?}");
    assert!((red_px[1] - p3_red.g).abs() < 0.005, "P3 red g negative preserved: {red_px:?} vs {p3_red:?}");
    assert!((red_px[2] - p3_red.b).abs() < 0.005, "P3 red b negative preserved: {red_px:?} vs {p3_red:?}");
    assert!((red_px[3] - 1.0).abs() < 0.005);

    // 0.5-opacity P3 green over opaque black preserves negative r/b channels through compositing.
    let green_px = sample(24, 8);
    assert!((green_px[0] - p3_green.r * 0.5).abs() < 0.005, "P3 green*0.5 r: {green_px:?}");
    assert!((green_px[1] - p3_green.g * 0.5).abs() < 0.005, "P3 green*0.5 g: {green_px:?}");
    assert!((green_px[2] - p3_green.b * 0.5).abs() < 0.005, "P3 green*0.5 b: {green_px:?}");
    assert!((green_px[3] - 1.0).abs() < 0.005);
}
