//! GPU readback tests for [`OutputResolve`]: default opaque SDR-referred resolve on `Rgba16Float`,
//! opt-in [`ResolveMode::Headroom`] and [`ResolveMode::Linear`] extended highlights,
//! [`OutputAlpha::Premultiplied`] coverage + additive atmospheric light, and normalized-target
//! fallback without stray empty-pixel dither.
//! Skips cleanly when no adapter is found and `RUNE_ALLOW_NO_GPU=1` is set.

use rune_light::{Light, LightRenderer, OutputAlpha, OutputResolve, Prim, ResolveMode, Scene, Settings};

const W: u32 = 64;
const H: u32 = 64;

fn f32_to_f16(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let mant = bits & 0x007f_ffff;
    if exp == 255 {
        return sign | 0x7c00 | if mant != 0 { 1 } else { 0 };
    }
    let e = exp - 127 + 15;
    if e >= 31 {
        return sign | 0x7c00;
    }
    if e <= 0 {
        if e < -10 {
            return sign;
        }
        let m = (mant | 0x0080_0000) >> (1 - e + 13);
        return sign | (m as u16);
    }
    sign | ((e as u16) << 10) | ((mant >> 13) as u16)
}

fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits >> 15) << 31;
    let exp = u32::from((bits >> 10) & 0x1f);
    let mant = u32::from(bits & 0x3ff);
    if exp == 0 {
        if mant == 0 {
            return f32::from_bits(sign);
        }
        let v = (mant as f32) * 2.0f32.powi(-24);
        return if sign != 0 { -v } else { v };
    }
    if exp == 31 {
        return f32::from_bits(sign | 0x7f80_0000 | (mant << 13));
    }
    f32::from_bits(sign | ((exp + 112) << 23) | (mant << 13))
}

fn rgba16f_texture(device: &rune_gpu::Device, queue: &rune_gpu::Queue, fill: impl Fn(u32, u32) -> [f32; 4]) -> rune_gpu::Texture {
    let tex = device.create_texture(&rune_gpu::TextureDescriptor {
        label: None,
        size: rune_gpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: rune_gpu::TextureFormat::Rgba16Float,
        usage: rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_DST | rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let mut data = Vec::with_capacity((W * H * 8) as usize);
    for y in 0..H {
        for x in 0..W {
            for c in fill(x, y) {
                data.extend_from_slice(&f32_to_f16(c).to_le_bytes());
            }
        }
    }
    queue.write_texture(
        rune_gpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: rune_gpu::Origin3d::ZERO, aspect: rune_gpu::TextureAspect::All },
        &data,
        rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(W * 8), rows_per_image: Some(H) },
        rune_gpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
    );
    tex
}

fn out_texture(device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> rune_gpu::Texture {
    device.create_texture(&rune_gpu::TextureDescriptor {
        label: None,
        size: rune_gpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    })
}

fn read_rgba16f(device: &rune_gpu::Device, queue: &rune_gpu::Queue, tex: &rune_gpu::Texture) -> Vec<[f32; 4]> {
    let row_bytes = W * 8;
    let padded = row_bytes.div_ceil(256) * 256;
    let buf = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("resolve readback f16"),
        size: u64::from(padded * H),
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        rune_gpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: rune_gpu::Origin3d::ZERO, aspect: rune_gpu::TextureAspect::All },
        rune_gpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: Some(H) },
        },
        rune_gpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
    );
    queue.submit([enc.finish()]);
    let slice = buf.slice(..);
    slice.map_async(rune_gpu::MapMode::Read, |_| {});
    device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
    let data = slice.get_mapped_range().expect("mapped");
    let mut out = Vec::with_capacity((W * H) as usize);
    for y in 0..H as usize {
        let row = &data[y * padded as usize..y * padded as usize + row_bytes as usize];
        for px in row.as_chunks::<8>().0 {
            let f = |i: usize| f16_to_f32(u16::from_le_bytes([px[i], px[i + 1]]));
            out.push([f(0), f(2), f(4), f(6)]);
        }
    }
    drop(data);
    buf.unmap();
    out
}

fn read_rgba8(device: &rune_gpu::Device, queue: &rune_gpu::Queue, tex: &rune_gpu::Texture) -> Vec<[u8; 4]> {
    let row_bytes = W * 4;
    let padded = row_bytes.div_ceil(256) * 256;
    let buf = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("resolve readback u8"),
        size: u64::from(padded * H),
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        rune_gpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: rune_gpu::Origin3d::ZERO, aspect: rune_gpu::TextureAspect::All },
        rune_gpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: Some(H) },
        },
        rune_gpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
    );
    queue.submit([enc.finish()]);
    let slice = buf.slice(..);
    slice.map_async(rune_gpu::MapMode::Read, |_| {});
    device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
    let data = slice.get_mapped_range().expect("mapped");
    let mut out = Vec::with_capacity((W * H) as usize);
    for y in 0..H as usize {
        let row = &data[y * padded as usize..y * padded as usize + row_bytes as usize];
        for px in row.as_chunks::<4>().0 {
            out.push(*px);
        }
    }
    drop(data);
    buf.unmap();
    out
}

fn shoulder(x: f32, headroom: f32) -> f32 {
    let k = 0.8 * headroom;
    let r = headroom - k;
    let over = (x - k).max(0.0);
    x.min(k) + r * (1.0 - (-over / r).exp())
}

#[test]
fn float_default_resolve_is_sdr_opaque() {
    let Some(gpu) = rune::render::Gpu::test_headless() else { return };
    let base = rgba16f_texture(&gpu.device, &gpu.queue, |x, _| {
        if x < W / 2 { [2.0, 2.0, 2.0, 1.0] } else { [0.0; 4] }
    });
    let text = rgba16f_texture(&gpu.device, &gpu.queue, |_, _| [0.0; 4]);
    let out = out_texture(&gpu.device, rune_gpu::TextureFormat::Rgba16Float);
    let (bv, tv, ov) = (
        base.create_view(&Default::default()),
        text.create_view(&Default::default()),
        out.create_view(&Default::default()),
    );
    let mut renderer = LightRenderer::new(&gpu.device, &gpu.queue, W, H, rune_gpu::TextureFormat::Rgba16Float);
    assert_eq!(renderer.output_resolve(), OutputResolve::SDR_OPAQUE);
    assert_eq!(renderer.effective_output_resolve(), OutputResolve::SDR_OPAQUE);

    let lamp = Light::point(16.0, 32.0, 20.0).intensity(4.0).radius(8.0).range(800.0);
    let scene = Scene {
        prims: &[],
        lights: &[lamp],
        settings: Settings { ambient: [1.0, 1.0, 1.0], exposure: 1.0, gi: None, ..Settings::default() },
        emission: None,
    };
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    assert!(renderer.render(&gpu.device, &gpu.queue, &mut enc, &scene, &bv, &tv, &ov));
    gpu.queue.submit([enc.finish()]);

    let px = read_rgba16f(&gpu.device, &gpu.queue, &out);
    let bright = px[(32 * W + 16) as usize];
    for ch in 0..3 {
        assert!(bright[ch] > 0.95 && bright[ch] <= 1.001, "expected SDR shoulder cap on ch {ch}, got {bright:?}");
    }
    assert!((bright[3] - 1.0).abs() < 1e-3, "expected opaque alpha, got {bright:?}");

    let empty = px[(32 * W + 48) as usize];
    assert!((empty[3] - 1.0).abs() < 1e-3, "default Opaque must force alpha=1.0 on transparent input, got {empty:?}");
    assert!(empty[0] > 0.001, "default Opaque must retain albedo_floor/specular shading, got {empty:?}");
}

#[test]
fn float_linear_and_headroom_modes_preserve_extended_highlights() {
    let Some(gpu) = rune::render::Gpu::test_headless() else { return };
    let base = rgba16f_texture(&gpu.device, &gpu.queue, |_, _| [2.0, 1.0, 0.5, 1.0]);
    let text = rgba16f_texture(&gpu.device, &gpu.queue, |_, _| [0.0; 4]);
    let out = out_texture(&gpu.device, rune_gpu::TextureFormat::Rgba16Float);
    let (bv, tv, ov) = (
        base.create_view(&Default::default()),
        text.create_view(&Default::default()),
        out.create_view(&Default::default()),
    );
    let mut renderer = LightRenderer::new(&gpu.device, &gpu.queue, W, H, rune_gpu::TextureFormat::Rgba16Float);
    let prim = Prim::rect(0.0, 0.0, W as f32, H as f32).unlit();
    let lamp = Light::point(32.0, 32.0, 50.0).intensity(0.0);
    let scene = Scene {
        prims: &[prim],
        lights: &[lamp],
        settings: Settings { exposure: 1.5, gi: None, ..Settings::default() },
        emission: None,
    };

    let cases = [
        ("sdr", OutputResolve::SDR_OPAQUE, [shoulder(3.0, 1.0), shoulder(1.5, 1.0), 0.75]),
        ("headroom_2.5", OutputResolve::headroom(2.5), [shoulder(3.0, 2.5), 1.5, 0.75]),
        ("linear", OutputResolve::LINEAR_OPAQUE, [3.0, 1.5, 0.75]),
    ];
    for (label, mode, expected) in cases {
        renderer.set_output_resolve(mode);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        assert!(renderer.render(&gpu.device, &gpu.queue, &mut enc, &scene, &bv, &tv, &ov));
        gpu.queue.submit([enc.finish()]);
        let got = read_rgba16f(&gpu.device, &gpu.queue, &out)[(32 * W + 32) as usize];
        for ch in 0..3 {
            assert!(
                (got[ch] - expected[ch]).abs() < 0.01,
                "{label} ch {ch}: expected {}, got {got:?}",
                expected[ch]
            );
        }
        assert!((got[3] - 1.0).abs() < 1e-3, "{label}: expected alpha=1.0, got {got:?}");
    }
}

#[test]
fn premultiplied_alpha_preserves_coverage_and_additive_air() {
    let Some(gpu) = rune::render::Gpu::test_headless() else { return };
    let base = rgba16f_texture(&gpu.device, &gpu.queue, |x, y| match (x >= W / 2, y >= H / 2) {
        (false, false) => [0.0, 0.0, 0.0, 0.0],
        (true, false) => [0.2, 0.1, 0.05, 0.5],
        (false, true) => [0.0, 0.0, 0.0, 0.0],
        (true, true) => [0.2, 0.2, 0.2, 0.5],
    });
    let text = rgba16f_texture(&gpu.device, &gpu.queue, |x, y| match (x >= W / 2, y >= H / 2) {
        (false, false) => [0.0; 4],
        (true, false) => [0.0; 4],
        (false, true) => [0.4, 0.3, 0.2, 0.8],
        (true, true) => [0.3, 0.3, 0.3, 0.5],
    });
    let out = out_texture(&gpu.device, rune_gpu::TextureFormat::Rgba16Float);
    let (bv, tv, ov) = (
        base.create_view(&Default::default()),
        text.create_view(&Default::default()),
        out.create_view(&Default::default()),
    );
    let mut renderer = LightRenderer::new(&gpu.device, &gpu.queue, W, H, rune_gpu::TextureFormat::Rgba16Float);
    renderer.set_output_resolve(OutputResolve::LINEAR_PREMULTIPLIED);

    let settings = Settings {
        albedo_floor: 0.2,
        background_gloss: 0.9,
        gi: None,
        ..Settings::default()
    };

    // Pass 1: direct light with no bulb/shafts leaves fully transparent pixels at exact zero.
    let lamp = Light::point(8.5, 8.5, 30.0).intensity(3.0).radius(8.0).range(800.0);
    let scene = Scene { prims: &[], lights: &[lamp], settings, emission: None };
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    assert!(renderer.render(&gpu.device, &gpu.queue, &mut enc, &scene, &bv, &tv, &ov));
    gpu.queue.submit([enc.finish()]);
    let px = read_rgba16f(&gpu.device, &gpu.queue, &out);

    let empty = px[(8 * W + 8) as usize];
    for ch in 0..4 {
        assert!(empty[ch].abs() < 1e-4, "transparent pixel leaked on ch {ch}: {empty:?}");
    }
    let semi_surf = px[(8 * W + 48) as usize];
    assert!((semi_surf[3] - 0.5).abs() < 0.01, "expected base alpha 0.5, got {semi_surf:?}");
    let float_text = px[(48 * W + 8) as usize];
    assert!((float_text[3] - 0.8).abs() < 0.01, "expected floating glyph alpha 0.8, got {float_text:?}");
    assert!(float_text[0] > 0.1, "expected visible floating glyph rgb, got {float_text:?}");
    let text_over = px[(48 * W + 48) as usize];
    assert!((text_over[3] - 0.75).abs() < 0.01, "expected source-over alpha 0.75, got {text_over:?}");

    // Pass 2: bulb glow over an empty pixel stays additive (RGB > 1.0, alpha == 0.0).
    let bulb_lamp = Light::point(8.5, 8.5, 40.0).color([1.0, 0.5, 0.25]).intensity(2.0).radius(10.0).bulb(1.5);
    let bulb_scene = Scene { prims: &[], lights: &[bulb_lamp], settings, emission: None };
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    assert!(renderer.render(&gpu.device, &gpu.queue, &mut enc, &bulb_scene, &bv, &tv, &ov));
    gpu.queue.submit([enc.finish()]);
    let glow = read_rgba16f(&gpu.device, &gpu.queue, &out)[(8 * W + 8) as usize];
    assert!(glow[3].abs() < 1e-4, "additive air glow must not raise alpha, got {glow:?}");
    assert!(glow[0] > 2.5 && glow[1] > 1.2 && glow[2] > 0.5, "expected unclamped additive glow, got {glow:?}");
}

#[test]
fn normalized_target_falls_back_to_sdr_and_skips_empty_dither() {
    let Some(gpu) = rune::render::Gpu::test_headless() else { return };
    let base = rgba16f_texture(&gpu.device, &gpu.queue, |x, _| {
        if x < W / 2 { [0.0; 4] } else { [0.5, 0.5, 0.5, 1.0] }
    });
    let text = rgba16f_texture(&gpu.device, &gpu.queue, |_, _| [0.0; 4]);
    let out = out_texture(&gpu.device, rune_gpu::TextureFormat::Rgba8Unorm);
    let (bv, tv, ov) = (
        base.create_view(&Default::default()),
        text.create_view(&Default::default()),
        out.create_view(&Default::default()),
    );
    let mut renderer = LightRenderer::new(&gpu.device, &gpu.queue, W, H, rune_gpu::TextureFormat::Rgba8Unorm);
    renderer.set_output_resolve(OutputResolve::LINEAR_PREMULTIPLIED);
    assert_eq!(renderer.output_resolve(), OutputResolve::LINEAR_PREMULTIPLIED);
    assert_eq!(
        renderer.effective_output_resolve(),
        OutputResolve { mode: ResolveMode::Sdr, alpha: OutputAlpha::Premultiplied }
    );

    let lamp = Light::point(16.0, 32.0, 30.0).intensity(3.0).radius(10.0).range(800.0);
    let scene = Scene {
        prims: &[],
        lights: &[lamp],
        settings: Settings { seed: 1.23, albedo_floor: 0.2, background_gloss: 0.9, gi: None, ..Settings::default() },
        emission: None,
    };
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    assert!(renderer.render(&gpu.device, &gpu.queue, &mut enc, &scene, &bv, &tv, &ov));
    gpu.queue.submit([enc.finish()]);
    let px = read_rgba8(&gpu.device, &gpu.queue, &out);

    for y in 0..H {
        for x in 0..W / 2 {
            assert_eq!(px[(y * W + x) as usize], [0, 0, 0, 0], "stray RGB/alpha/dither at ({x}, {y})");
        }
    }
    let lit = px[(32 * W + 48) as usize];
    assert_eq!(lit[3], 255, "opaque half must keep alpha=255, got {lit:?}");
    assert!(lit[0] > 0, "opaque half must remain lit, got {lit:?}");
}
