//! Unit and live macOS Metal GPU tests for `WideColorDepth::{Float16, Compact}`:
//! builder defaults & propagation, `Tx::set_wide_color_depth` runtime switching, size invariants,
//! Display P3 gamut survival, 256-level dark sRGB precision, blending parity vs `Float16`, and
//! linear 3.0 switching.

use crate::{App, AppSpec, Cx, El, OverlaySpec, Runtime, Tx, WideColorDepth, WindowSpec, el};

fn empty_view(_: &(), _: &mut Cx<()>) -> El {
    el()
}

#[test]
fn wide_color_depth_builders_default_float16_and_preserve_size_invariants() {
    assert_eq!(WideColorDepth::default(), WideColorDepth::Float16);
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
        assert!(std::mem::size_of::<crate::runtime::Node>() <= 104, "Node must remain <= 104 bytes");
    }
    assert!(std::mem::size_of::<Tx>() <= 400, "Tx must remain <= 400 bytes");

    let spec = || AppSpec::new("WideCompact", (320.0, 200.0), || (), empty_view);
    let default_app = App::new(spec());
    assert_eq!(default_app.wide_color_depth, WideColorDepth::Float16);

    let compact_app = App::new(spec())
        .wide_color(true)
        .wide_color_depth(WideColorDepth::Compact);
    assert_eq!(compact_app.wide_color_depth, WideColorDepth::Compact);
    assert_eq!(
        compact_app.wide_color_depth(WideColorDepth::Float16).wide_color_depth,
        WideColorDepth::Float16
    );

    let from_app = WindowSpec::from_app(
        "main",
        App::new(spec()).wide_color(true).wide_color_depth(WideColorDepth::Compact),
    );
    assert_eq!(from_app.app.wide_color_depth, WideColorDepth::Compact);

    let via_spec = WindowSpec::new("main", spec())
        .wide_color(true)
        .wide_color_depth(WideColorDepth::Compact);
    assert_eq!(via_spec.app.wide_color_depth, WideColorDepth::Compact);

    let overlay = OverlaySpec::new("hud", (200.0, 80.0), empty_view)
        .wide_color(true)
        .wide_color_depth(WideColorDepth::Compact);
    assert_eq!(overlay.wide_color_depth, WideColorDepth::Compact);
}

#[test]
fn tx_set_wide_color_depth_latches_and_last_call_wins() {
    let mut rt = Runtime::new((), empty_view, (320.0, 200.0), crate::Env::new(true, 1.0));
    assert_eq!(rt.wide_color_depth(), WideColorDepth::Float16);
    rt.frame(0.0);

    // Switching depth via Tx marks dirty and updates Runtime::wide_color_depth.
    rt.update(|_, tx| {
        tx.set_wide_color_depth(WideColorDepth::Compact);
    });
    assert_eq!(rt.wide_color_depth(), WideColorDepth::Compact);

    // Multiple calls in one turn merge with later-wins semantics.
    let mut first = Tx::default();
    first.set_wide_color_depth(WideColorDepth::Compact);
    let mut later = Tx::default();
    later.set_wide_color_depth(WideColorDepth::Float16);
    let later_cold = *later.cold.take().expect("cold boxed");
    first.cold_mut().merge(later_cold);
    assert_eq!(
        first.cold().and_then(|c| c.wide_color_depth),
        Some(WideColorDepth::Float16)
    );

    rt.update(|_, tx| {
        tx.set_wide_color_depth(WideColorDepth::Float16);
    });
    assert_eq!(rt.wide_color_depth(), WideColorDepth::Float16);
}

#[cfg(all(target_os = "macos", feature = "metal-backend"))]
mod metal_gpu_tests {
    use crate::frame::capture::{CaptureKind, CapturedData, PendingCapture, encode_gpu_captures};
    use crate::gpu::CompactWideColorFormat;
    use crate::render::{Gpu, Renderer};
    use crate::{Color, Cx, El, Env, LinearFramePixels, Pixels, Runtime, TextStyle, el, row, text};

    fn srgb_grey(level: u8) -> Color {
        let lin = crate::color::srgb_decode(f32::from(level) / 255.0);
        Color { r: lin, g: lin, b: lin, a: 1.0 }
    }

    fn solid_fill_view(color: &Color, _: &mut Cx<Color>) -> El {
        el().w_full().h_full().fill(*color)
    }

    fn render_and_capture_linear<S: 'static>(
        gpu: &Gpu,
        renderer: &mut Renderer,
        rt: &mut Runtime<S>,
        w: u32,
        h: u32,
        compact: Option<CompactWideColorFormat>,
    ) -> LinearFramePixels {
        let desc = rune_gpu::TextureDescriptor {
            label: Some("wide color compact test target"),
            size: rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: rune_gpu::TextureFormat::Rgba16Float,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        };
        let texture = match compact {
            Some(fmt) => crate::gpu::metal::create_compact_wide_color_texture(&gpu.device, &desc, fmt)
                .expect("Apple3+ BGR10_XR* texture"),
            None => gpu.device.create_texture(&desc),
        };
        let view = texture.create_view(&Default::default());
        rt.frame(0.0);
        let core = rt.core_mut();
        renderer.upload_images(&gpu.device, &gpu.queue, &mut core.images);
        renderer.set_fade_stops(core.fade_stops());
        renderer.set_element_shaders(core.element_shaders());
        renderer.set_layer_masks(core.layer_masks());
        renderer.set_layer_motion_blurs(core.layer_motion_blurs());
        renderer.set_layer_scroll_fade_blurs(core.layer_scroll_fade_blurs());
        renderer.set_backdrop_filters(core.backdrop_filters());
        renderer.core.prepare_offscreen_instances(
            &gpu.device,
            &gpu.queue,
            &mut core.text.atlas,
            &core.instances,
            (w, h),
        );
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &view, core.clear_color());
        let batch = encode_gpu_captures(
            &gpu.device,
            &mut encoder,
            &texture,
            true,
            rune_gpu::TextureFormat::Rgba16Float,
            renderer.srgb_blend(),
            (w, h),
            core.env.scale,
            vec![PendingCapture { id: 1, rect: None, kind: CaptureKind::LinearF32 }],
            &mut |_, _| {},
        )
        .expect("capture batch");
        renderer.submit(&gpu.queue, encoder);
        let mut out = batch.finish_blocking(&gpu.device);
        let (_, res) = out.pop().expect("one capture result");
        match res.expect("linear capture ok") {
            CapturedData::LinearF32(px) => px,
            CapturedData::Srgb8(_) => panic!("expected LinearFramePixels"),
        }
    }

    #[test]
    fn metal_compact_wide_color_p3_red_gamut_survives_both_blend_modes() {
        let Some(gpu) = Gpu::test_headless() else { return };
        if !crate::gpu::metal::supports_bgr10_xr(&gpu.device) {
            return;
        }
        let p3_red = Color::p3(1.0, 0.0, 0.0);
        for (srgb_blend, compact_fmt) in [
            (false, CompactWideColorFormat::Bgr10XrSrgb),
            (true, CompactWideColorFormat::Bgr10Xr),
        ] {
            let mut rt = Runtime::new(
                p3_red,
                solid_fill_view,
                (32.0, 32.0),
                Env::new(true, 1.0),
            );
            rt.set_srgb_blend(srgb_blend);
            let mut renderer = Renderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba16Float);
            renderer.set_srgb_blend(srgb_blend);
            let px = render_and_capture_linear(&gpu, &mut renderer, &mut rt, 32, 32, Some(compact_fmt));
            let [r, g, b, a] = px.pixel(16, 16).expect("center pixel");
            assert!(
                (r - 1.2249).abs() <= 0.004,
                "srgb_blend={srgb_blend}: P3 red R={r} outside 1.2249 +- 0.004"
            );
            assert!(
                (g - (-0.0421)).abs() <= 0.004 && g < 0.0,
                "srgb_blend={srgb_blend}: P3 red negative G={g} must survive"
            );
            assert!(
                (b - (-0.0196)).abs() <= 0.004 && b < 0.0,
                "srgb_blend={srgb_blend}: P3 red negative B={b} must survive"
            );
            assert_eq!(a, 1.0);
        }
    }

    #[test]
    fn metal_compact_wide_color_preserves_256_dark_srgb_grey_bars() {
        let Some(gpu) = Gpu::test_headless() else { return };
        if !crate::gpu::metal::supports_bgr10_xr(&gpu.device) {
            return;
        }
        let (w, h) = (1024u32, 8u32); // 256 vertical bars × 4 px wide.
        fn view(_: &(), _: &mut Cx<()>) -> El {
            let mut strip = row().w_full().h_full();
            for level in 0..=255u8 {
                strip = strip.child(el().size(4.0, 8.0).fill(srgb_grey(level)));
            }
            strip
        }
        for (srgb_blend, compact_fmt) in [
            (false, CompactWideColorFormat::Bgr10XrSrgb),
            (true, CompactWideColorFormat::Bgr10Xr),
        ] {
            let mut rt = Runtime::new((), view, (w as f32, h as f32), Env::new(true, 1.0));
            rt.set_srgb_blend(srgb_blend);
            let mut renderer = Renderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba16Float);
            renderer.set_srgb_blend(srgb_blend);
            let px = render_and_capture_linear(&gpu, &mut renderer, &mut rt, w, h, Some(compact_fmt));
            let mut prev = -1.0f32;
            for level in 0..=255u32 {
                let [r, _, _, _] = px.pixel(level * 4 + 2, 4).expect("bar center");
                let enc = crate::color::extended_srgb_encode(r);
                let expected = level as f32 / 255.0;
                assert!(
                    enc > prev,
                    "srgb_blend={srgb_blend}: dark sRGB grey level {level} merged ({enc} <= {prev})"
                );
                assert!(
                    (enc - expected).abs() <= 1.0 / 512.0,
                    "srgb_blend={srgb_blend}: level {level} encoded {enc} vs {expected} (> 1/512)"
                );
                prev = enc;
            }
        }
    }

    #[test]
    fn metal_compact_wide_color_blending_matches_float16_in_both_modes() {
        let Some(gpu) = Gpu::test_headless() else { return };
        if !crate::gpu::metal::supports_bgr10_xr(&gpu.device) {
            return;
        }
        type BlendState = (u32, u32, Color, Pixels);
        fn blend_view((w, h, bg, pic): &BlendState, _: &mut Cx<BlendState>) -> El {
            row()
                .size(*w as f32, *h as f32)
                .fill(*bg)
                .gap(12.0)
                .padding(10.0)
                // 50% white over P3 red.
                .child(el().size(36.0, 44.0).fill(Color::WHITE.alpha(0.5)))
                // 20 pt blurred shadow.
                .child(
                    el().size(36.0, 44.0)
                        .fill(srgb_grey(245))
                        .shadow(0.0, 20.0, Color::BLACK.alpha(0.55)),
                )
                // Anti-aliased 13 pt text.
                .child(text("Aa13").font(TextStyle::new(13.0, 400.0)).color(Color::WHITE))
                // Translucent image.
                .child(el().size(32.0, 32.0).pixels(pic))
        }

        let (w, h) = (200u32, 80u32);
        let p3_red = Color::p3(1.0, 0.0, 0.0);
        let img = Pixels::new();
        img.set(16, 16, [40u8, 180, 220, 140].repeat(16 * 16));

        for (srgb_blend, compact_fmt) in [
            (false, CompactWideColorFormat::Bgr10XrSrgb),
            (true, CompactWideColorFormat::Bgr10Xr),
        ] {
            let make_rt = || {
                let mut rt = Runtime::new(
                    (w, h, p3_red, img.clone()),
                    blend_view,
                    (w as f32, h as f32),
                    Env::new(true, 1.0),
                );
                rt.set_srgb_blend(srgb_blend);
                rt
            };

            let mut rt_compact = make_rt();
            let mut rt_f16 = make_rt();
            let mut renderer = Renderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba16Float);
            renderer.set_srgb_blend(srgb_blend);

            let compact_px =
                render_and_capture_linear(&gpu, &mut renderer, &mut rt_compact, w, h, Some(compact_fmt));
            let f16_px =
                render_and_capture_linear(&gpu, &mut renderer, &mut rt_f16, w, h, None);

            // `BGR10_XR*` quantizes extended sRGB at `1 / 510` (`(u10 - 384) / 510`). Two-pass
            // destination-read + write blending (background fill quantized to the XR10 grid, then
            // read back and blended with translucent overlays, shadows, or AA text and quantized
            // again, plus half-float rounding on the Float16 reference) can exceed 1 XR10 LSB;
            // allow up to 2 XR10 quantization steps (`2 / 510 ≈ 0.00392`).
            let tol = 2.0 / 510.0;
            let mut max_err = 0.0f32;
            for (c_px, f_px) in compact_px.rgba.iter().zip(f16_px.rgba.iter()) {
                for ch in 0..3 {
                    let ec = crate::color::extended_srgb_encode(c_px[ch]);
                    let ef = crate::color::extended_srgb_encode(f_px[ch]);
                    let diff = (ec - ef).abs();
                    if diff > max_err {
                        max_err = diff;
                    }
                    assert!(
                        diff <= tol,
                        "srgb_blend={srgb_blend}: compact vs float16 encoded diff {diff} > {tol} (compact={c_px:?}, f16={f_px:?})"
                    );
                }
            }
            assert!(max_err <= tol);
        }
    }

    #[test]
    fn metal_compact_vs_float16_hdr_headroom_clamp_at_linear_three() {
        let Some(gpu) = Gpu::test_headless() else { return };
        if !crate::gpu::metal::supports_bgr10_xr(&gpu.device) {
            return;
        }
        let hdr_white = Color { r: 3.0, g: 3.0, b: 3.0, a: 1.0 };
        let mut rt = Runtime::new(
            hdr_white,
            solid_fill_view,
            (16.0, 16.0),
            Env::new(true, 1.0),
        );
        rt.set_srgb_blend(false);
        let mut renderer = Renderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba16Float);
        renderer.set_srgb_blend(false);

        let compact_px = render_and_capture_linear(
            &gpu,
            &mut renderer,
            &mut rt,
            16,
            16,
            Some(CompactWideColorFormat::Bgr10XrSrgb),
        );
        let f16_px = render_and_capture_linear(&gpu, &mut renderer, &mut rt, 16, 16, None);

        let c = compact_px.pixel(8, 8).unwrap();
        let f = f16_px.pixel(8, 8).unwrap();
        for ch in 0..3 {
            assert!(
                (c[ch] - 1.67).abs() < 0.03,
                "Compact must clamp linear 3.0 white to ~1.67, got {c:?}"
            );
            assert!(
                (f[ch] - 3.0).abs() < 0.01,
                "Float16 must preserve linear 3.0 white, got {f:?}"
            );
        }
    }
}