use std::sync::Arc;

use crate::{Cx, El, Env, ImageCache, ImageLimits, Runtime, el};

fn encode_wide_png(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    enc.set_filter(png::Filter::NoFilter);
    let mut writer = enc.write_header().expect("png header");
    let mut stream = writer.stream_writer().expect("png stream");
    let row = rgb.repeat(w as usize);
    use std::io::Write;
    for _ in 0..h {
        stream.write_all(&row).expect("png row");
    }
    stream.finish().expect("png finish");
    drop(writer);
    out
}

#[test]
fn scaled_image_over_8192_source_side_renders_in_runtime_when_opted_in() {
    let _image_lock = super::image_upload_offthread_tests::lock_gpu_image_test_shared();
    let dir = std::env::temp_dir().join(format!(
        "rune-scaled-image-{}",
        crate::time::system_now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("panorama.png");
    std::fs::write(&path, encode_wide_png(9000, 90, [30, 140, 220])).unwrap();

    let cache = ImageCache::new(Arc::new(|| {}));
    // Default ceiling still rejects sources over 8192 px a side.
    assert!(cache.file_scaled(&path, 450.0, 1.0).wait().is_err());

    // Opt-in source side decodes and downscales cleanly into a display-sized texture.
    let limits = ImageLimits::new().with_max_source_side(16_384);
    let img = cache.file_scaled_with_limits(&path, 450.0, 1.0, limits);
    assert_eq!(img.wait(), Ok([450, 5]));

    fn view(p: &crate::Pixels, _: &mut Cx<crate::Pixels>) -> El {
        el().size(450.0, 5.0).pixels(p)
    }
    let mut rt = Runtime::new(img.pixels().clone(), view, (450.0, 20.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(
        rt.instances.iter().any(|i| i.params[1] == crate::render::KIND_IMAGE),
        "downscaled >8192 px source must emit a KIND_IMAGE instance"
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn srgb_blend_bilinear_filters_in_srgb_while_linear_blend_keeps_linear_light() {
    use super::{
        Blend, Gpu, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer, RunKind,
        blend_state, cpu_boot, dxbc, variant,
    };
    use crate::{Color, Pixels};
    let _image_lock = super::image_upload_offthread_tests::lock_gpu_image_test_shared();

    const W: u32 = 32;
    const H: u32 = 16;
    let clear = [0.0, 0.0, 0.0, 1.0];

    // 2x1 steps drawn across an odd 31 px width so pixel (15, 8) (centre 15.5 -> uv_pos.x = 1.0)
    // lands on the exact bilinear midpoint f = 0.5 between texel 0 and texel 1:
    // - opaque white | black: sRGB midpoint = 128, linear-light midpoint = srgb_encode(0.5) ≈ 188.
    // - translucent white (a=128) | opaque black: premul sRGB midpoint ≈ 64 (linear-light bug ≈ 117).
    let cases: &[(&str, [u8; 8], u8, Option<u8>)] = &[
        ("opaque white/black", [255, 255, 255, 255, 0, 0, 0, 255], 128, Some(188)),
        ("translucent white/black", [255, 255, 255, 128, 0, 0, 0, 255], 64, None),
    ];

    let gpu = Gpu::test_headless();
    let cache = ImageCache::new(Arc::new(|| {}));

    for &(label, rgba, want_srgb, want_linear) in cases {
        let straight = Pixels::new();
        straight.set(2, 1, rgba.to_vec());
        let decoded = cache.rgba(2, 1, rgba.to_vec());
        decoded.wait().expect("decodes 2x1 step");

        for (kind_label, px, is_premul) in [
            ("straight", straight, false),
            ("premultiplied", decoded.pixels().clone(), true),
        ] {
            let mut rt_srgb = Runtime::new(
                px.clone(),
                |p, _| {
                    el().size(W as f32, H as f32)
                        .fill(Color::BLACK)
                        .child(el().absolute(0.0, 0.0).size(31.0, 16.0).pixels(p))
                },
                (W as f32, H as f32),
                Env::new(true, 1.0),
            );
            rt_srgb.set_srgb_blend(true);
            rt_srgb.frame(0.0);

            // 1. CPU reference (`cpu_boot::paint`) filters in premultiplied sRGB encoding.
            let scene = cpu_boot::Scene::new(&rt_srgb.instances, &rt_srgb.text.atlas, &rt_srgb.images, (W, H), clear)
                .srgb_blend(true);
            assert_eq!(scene.needs_gpu(), None, "{label}/{kind_label}: CPU paintable");
            let mut cpu_bgra = vec![0u8; (W * H * 4) as usize];
            cpu_boot::paint(&scene, &mut cpu_boot::Target::new(&mut cpu_bgra, W, H), 1)
                .expect("CPU paints 2x1 step");
            let mid_at = ((8 * W + 15) * 4) as usize;
            let cpu_mid = [cpu_bgra[mid_at + 2], cpu_bgra[mid_at + 1], cpu_bgra[mid_at]];
            for c in cpu_mid {
                assert!(
                    c.abs_diff(want_srgb) <= 2,
                    "{label}/{kind_label} CPU srgb_blend midpoint got {cpu_mid:?}, want ~{want_srgb}",
                );
            }

            let Some(gpu) = &gpu else { continue };
            let (device, queue) = (&gpu.device, &gpu.queue);

            // 2. GPU sRGB-blend frame (`OFFSCREEN_FORMAT`): uber shader + `image_fast.wgsl`.
            let mut ren_srgb = Renderer::try_create(device, OFFSCREEN_FORMAT, false).expect("srgb renderer");
            ren_srgb.attach_gpu(gpu);
            assert!(ren_srgb.srgb_blend());
            ren_srgb.pinned_building.cancel_and_join();
            ren_srgb.pinned = Some(Vec::new());
            ren_srgb.upload_images(device, queue, &mut rt_srgb.images);
            ren_srgb.prepare(device, queue, &mut rt_srgb.text.atlas, &rt_srgb.instances, (W, H));
            let tgt_srgb = Offscreen::with_format(device, W, H, OFFSCREEN_FORMAT);
            let mut enc = device.create_command_encoder(&Default::default());
            ren_srgb.draw(&mut enc, &tgt_srgb.view, clear);
            tgt_srgb.copy(&mut enc);
            ren_srgb.submit(queue, enc);
            let gpu_srgb = tgt_srgb.read(device);

            let gpu_mid = [gpu_srgb[mid_at], gpu_srgb[mid_at + 1], gpu_srgb[mid_at + 2]];
            for c in gpu_mid {
                assert!(
                    c.abs_diff(want_srgb) <= 2,
                    "{label}/{kind_label} GPU uber srgb_blend midpoint got {gpu_mid:?}, want ~{want_srgb}",
                );
            }
            let d = cpu_boot::drift(
                cpu_boot::Pixels::bgra(&cpu_bgra, W, H, W as usize * 4),
                cpu_boot::Pixels::rgba(&gpu_srgb, W, H, W as usize * 4),
            );
            assert!(d.max <= 1, "{label}/{kind_label} CPU/GPU srgb_blend drift: {d:?}");

            if is_premul {
                assert!(
                    ren_srgb.kinds.iter().any(|k| matches!(k, RunKind::FastImage | RunKind::FastImageLarge)),
                    "{label}: premultiplied 2x1 step must route to image_fast",
                );
                let fast_shader = dxbc::Shaders::one(device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
                    label: Some("test srgb image_fast"),
                    source: rune_gpu::ShaderSource::Wgsl(variant::image_fast_wgsl().into()),
                }));
                let fast_pipe = Renderer::pipeline_with(
                    device,
                    &ren_srgb.layout,
                    &fast_shader,
                    OFFSCREEN_FORMAT,
                    ren_srgb.vertex_entry,
                    "test srgb image_fast",
                    blend_state(Blend::SourceOver),
                );
                let mut pinned = vec![None; variant::PINNED_SLOTS];
                pinned[variant::PINNED_SLOT_IMAGE_FAST] = Some(fast_pipe);
                ren_srgb.pinned = Some(pinned);
                let mut enc = device.create_command_encoder(&Default::default());
                ren_srgb.draw(&mut enc, &tgt_srgb.view, clear);
                tgt_srgb.copy(&mut enc);
                ren_srgb.submit(queue, enc);
                let fast_srgb = tgt_srgb.read(device);
                let max_fast_diff = gpu_srgb.iter().zip(&fast_srgb).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
                assert!(
                    max_fast_diff <= 1,
                    "{label}: image_fast.wgsl drifted from uber on srgb_blend by {max_fast_diff} LSB",
                );
            }

            // 3. GPU linear-blend frame (`OFFSCREEN_FORMAT_LINEAR`): stays untouched in linear light.
            if let Some(want_lin) = want_linear {
                let mut rt_lin = Runtime::new(
                    px,
                    |p, _| {
                        el().size(W as f32, H as f32)
                            .fill(Color::BLACK)
                            .child(el().absolute(0.0, 0.0).size(31.0, 16.0).pixels(p))
                    },
                    (W as f32, H as f32),
                    Env::new(true, 1.0),
                );
                rt_lin.set_srgb_blend(false);
                rt_lin.frame(0.0);

                let mut ren_lin = Renderer::try_create(device, OFFSCREEN_FORMAT_LINEAR, false)
                    .expect("linear renderer");
                ren_lin.attach_gpu(gpu);
                assert!(!ren_lin.srgb_blend());
                ren_lin.pinned_building.cancel_and_join();
                ren_lin.pinned = Some(Vec::new());
                ren_lin.upload_images(device, queue, &mut rt_lin.images);
                ren_lin.prepare(device, queue, &mut rt_lin.text.atlas, &rt_lin.instances, (W, H));
                let tgt_lin = Offscreen::with_format(device, W, H, OFFSCREEN_FORMAT_LINEAR);
                let mut enc = device.create_command_encoder(&Default::default());
                ren_lin.draw(&mut enc, &tgt_lin.view, clear);
                tgt_lin.copy(&mut enc);
                ren_lin.submit(queue, enc);
                let gpu_lin = tgt_lin.read(device);
                let lin_mid = [gpu_lin[mid_at], gpu_lin[mid_at + 1], gpu_lin[mid_at + 2]];
                for c in lin_mid {
                    assert!(
                        c.abs_diff(want_lin) <= 2,
                        "{label}/{kind_label} GPU uber linear-blend midpoint got {lin_mid:?}, want ~{want_lin}",
                    );
                }

                if is_premul {
                    let fast_shader = dxbc::Shaders::one(device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
                        label: Some("test linear image_fast"),
                        source: rune_gpu::ShaderSource::Wgsl(variant::image_fast_wgsl().into()),
                    }));
                    let fast_pipe = Renderer::pipeline_with(
                        device,
                        &ren_lin.layout,
                        &fast_shader,
                        OFFSCREEN_FORMAT_LINEAR,
                        ren_lin.vertex_entry,
                        "test linear image_fast",
                        blend_state(Blend::SourceOver),
                    );
                    let mut pinned = vec![None; variant::PINNED_SLOTS];
                    pinned[variant::PINNED_SLOT_IMAGE_FAST] = Some(fast_pipe);
                    ren_lin.pinned = Some(pinned);
                    let mut enc = device.create_command_encoder(&Default::default());
                    ren_lin.draw(&mut enc, &tgt_lin.view, clear);
                    tgt_lin.copy(&mut enc);
                    ren_lin.submit(queue, enc);
                    let fast_lin = tgt_lin.read(device);
                    let max_lin_diff = gpu_lin.iter().zip(&fast_lin).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
                    assert!(
                        max_lin_diff <= 1,
                        "{label}: image_fast.wgsl drifted from uber on linear-blend by {max_lin_diff} LSB",
                    );
                }
            }
        }
    }
}

#[test]
fn srgb_blend_scaled_image_of_vector_line_matches_vector_coverage() {
    use super::{
        Blend, Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer, RunKind, blend_state, cpu_boot, dxbc,
        variant,
    };
    use crate::{Color, LineCap, Pixels, Shape};
    let _image_lock = super::image_upload_offthread_tests::lock_gpu_image_test_shared();

    const DW: u32 = 256;
    const DH: u32 = 128;
    const SW: u32 = 200;
    const SH: u32 = 100;
    const SCALE: f32 = SH as f32 / DH as f32;
    let clear = [0.0, 0.0, 0.0, 1.0];

    let mean_col_red = |buf: &[u8], w: u32, h: u32, is_rgba: bool| -> f64 {
        let ch = if is_rgba { 0usize } else { 2usize };
        let mut total = 0.0f64;
        for x in 48..208u32 {
            for y in 0..h {
                total += f64::from(buf[((y * w + x) * 4) as usize + ch]) / 255.0;
            }
        }
        total / 160.0
    };

    // 1. Render reference 3 px white vector line on black in an sRGB-blend frame.
    let mut rt_vec = Runtime::new(
        (),
        |_, _| {
            let line = Shape::new().line([16.0, 56.0], [240.0, 72.0], 3.0, LineCap::Round, Color::WHITE);
            el().size(DW as f32, DH as f32).fill(Color::BLACK).shape(line)
        },
        (DW as f32, DH as f32),
        Env::new(true, 1.0),
    );
    rt_vec.set_srgb_blend(true);
    rt_vec.frame(0.0);
    let mut vec_cpu = vec![0u8; (DW * DH * 4) as usize];
    let vec_scene = cpu_boot::Scene::new(&rt_vec.instances, &rt_vec.text.atlas, &rt_vec.images, (DW, DH), clear)
        .srgb_blend(true);
    cpu_boot::paint(&vec_scene, &mut cpu_boot::Target::new(&mut vec_cpu, DW, DH), 1)
        .expect("CPU paints vector line");
    let vec_cpu_mean = mean_col_red(&vec_cpu, DW, DH, false);

    // 2. Rasterize the same line at (200x100) and scale it to (256x128) (1.28x upscale).
    let mut rt_src = Runtime::new(
        (),
        |_, _| {
            let line = Shape::new().line(
                [16.0 * SCALE, 56.0 * SCALE],
                [240.0 * SCALE, 72.0 * SCALE],
                3.0 * SCALE,
                LineCap::Round,
                Color::WHITE,
            );
            el().size(SW as f32, SH as f32).fill(Color::BLACK).shape(line)
        },
        (SW as f32, SH as f32),
        Env::new(true, 1.0),
    );
    rt_src.set_srgb_blend(true);
    rt_src.frame(0.0);
    let mut src_bgra = vec![0u8; (SW * SH * 4) as usize];
    let src_scene = cpu_boot::Scene::new(&rt_src.instances, &rt_src.text.atlas, &rt_src.images, (SW, SH), clear)
        .srgb_blend(true);
    cpu_boot::paint(&src_scene, &mut cpu_boot::Target::new(&mut src_bgra, SW, SH), 1)
        .expect("CPU rasterizes source line");
    let mut src_rgba = Vec::with_capacity(src_bgra.len());
    for p in src_bgra.as_chunks::<4>().0 {
        src_rgba.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
    }

    let straight = Pixels::new();
    straight.set(SW, SH, src_rgba.clone());
    let cache = ImageCache::new(Arc::new(|| {}));
    let premul = cache.rgba(SW, SH, src_rgba);
    premul.wait().expect("decodes premultiplied rasterized line");

    let gpu = Gpu::test_headless();
    let vec_gpu_mean = gpu.as_ref().map(|gpu| {
        let mut ren = Renderer::try_create(&gpu.device, OFFSCREEN_FORMAT, false).expect("srgb renderer");
        ren.attach_gpu(gpu);
        assert!(ren.srgb_blend());
        let target = Offscreen::new(&gpu.device, DW, DH);
        ren.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt_vec);
        let px = target.read(&gpu.device);
        mean_col_red(&px, DW, DH, true)
    });

    for (kind_label, px, is_premul) in [
        ("straight", straight, false),
        ("premultiplied", premul.pixels().clone(), true),
    ] {
        let mut rt_img = Runtime::new(
            px,
            |p, _| el().size(DW as f32, DH as f32).fill(Color::BLACK).pixels(p),
            (DW as f32, DH as f32),
            Env::new(true, 1.0),
        );
        rt_img.set_srgb_blend(true);
        rt_img.frame(0.0);

        let mut img_cpu = vec![0u8; (DW * DH * 4) as usize];
        let img_scene = cpu_boot::Scene::new(&rt_img.instances, &rt_img.text.atlas, &rt_img.images, (DW, DH), clear)
            .srgb_blend(true);
        cpu_boot::paint(&img_scene, &mut cpu_boot::Target::new(&mut img_cpu, DW, DH), 1)
            .expect("CPU paints scaled image");
        let img_cpu_mean = mean_col_red(&img_cpu, DW, DH, false);
        assert!(
            (img_cpu_mean - vec_cpu_mean).abs() <= 0.1,
            "{kind_label} CPU scaled line coverage {img_cpu_mean:.3} drifted from vector {vec_cpu_mean:.3} (> 0.1 px)",
        );

        let (Some(gpu), Some(vec_gpu_mean)) = (&gpu, vec_gpu_mean) else { continue };
        let (device, queue) = (&gpu.device, &gpu.queue);
        let mut ren = Renderer::try_create(device, OFFSCREEN_FORMAT, false).expect("srgb renderer");
        ren.attach_gpu(gpu);
        ren.pinned_building.cancel_and_join();
        ren.pinned = Some(Vec::new());
        ren.upload_images(device, queue, &mut rt_img.images);
        ren.prepare(device, queue, &mut rt_img.text.atlas, &rt_img.instances, (DW, DH));
        let target = Offscreen::with_format(device, DW, DH, OFFSCREEN_FORMAT);
        let mut enc = device.create_command_encoder(&Default::default());
        ren.draw(&mut enc, &target.view, clear);
        target.copy(&mut enc);
        ren.submit(queue, enc);
        let img_gpu = target.read(device);

        let img_gpu_mean = mean_col_red(&img_gpu, DW, DH, true);
        assert!(
            (img_gpu_mean - vec_gpu_mean).abs() <= 0.1,
            "{kind_label} GPU uber scaled line coverage {img_gpu_mean:.3} drifted from vector {vec_gpu_mean:.3} (> 0.1 px)",
        );
        let d = cpu_boot::drift(
            cpu_boot::Pixels::bgra(&img_cpu, DW, DH, DW as usize * 4),
            cpu_boot::Pixels::rgba(&img_gpu, DW, DH, DW as usize * 4),
        );
        assert!(d.max <= 1, "{kind_label} CPU/GPU scaled line drift: {d:?}");

        if is_premul {
            assert!(
                ren.kinds.iter().any(|k| matches!(k, RunKind::FastImage | RunKind::FastImageLarge)),
                "premultiplied scaled line must route to image_fast",
            );
            let fast_shader = dxbc::Shaders::one(device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
                label: Some("test scaled line image_fast"),
                source: rune_gpu::ShaderSource::Wgsl(variant::image_fast_wgsl().into()),
            }));
            let fast_pipe = Renderer::pipeline_with(
                device,
                &ren.layout,
                &fast_shader,
                OFFSCREEN_FORMAT,
                ren.vertex_entry,
                "test scaled line image_fast",
                blend_state(Blend::SourceOver),
            );
            let mut pinned = vec![None; variant::PINNED_SLOTS];
            pinned[variant::PINNED_SLOT_IMAGE_FAST] = Some(fast_pipe);
            ren.pinned = Some(pinned);
            let mut enc = device.create_command_encoder(&Default::default());
            ren.draw(&mut enc, &target.view, clear);
            target.copy(&mut enc);
            ren.submit(queue, enc);
            let fast_gpu = target.read(device);
            let fast_gpu_mean = mean_col_red(&fast_gpu, DW, DH, true);
            assert!(
                (fast_gpu_mean - vec_gpu_mean).abs() <= 0.1,
                "premultiplied GPU image_fast scaled line coverage {fast_gpu_mean:.3} drifted from vector {vec_gpu_mean:.3} (> 0.1 px)",
            );
        }
    }
}
