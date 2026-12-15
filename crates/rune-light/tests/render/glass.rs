//! `glass.wgsl`'s one-ray path for glass without dispersion matches its eight-wavelength path. Skips when no
//! adapter is found and `RUNE_ALLOW_NO_GPU=1` is set.

use rune::render::{Gpu, Offscreen};
use rune_light::{Glass, GlassLight, GlassRenderer, GlassSettings};

const W: u32 = 96;
const H: u32 = 80;
const FORMAT: rune_gpu::TextureFormat = rune_gpu::TextureFormat::Rgba8Unorm;

fn texture_sized(gpu: &Gpu, w: u32, h: u32, format: rune_gpu::TextureFormat, texel: impl Fn(u32, u32) -> [u8; 4]) -> rune_gpu::Texture {
    let tex = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: None,
        size: rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_SRC | rune_gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let bytes: Vec<u8> = (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).flat_map(|(x, y)| texel(x, y)).collect();
    gpu.queue.write_texture(
        rune_gpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: rune_gpu::Origin3d::ZERO, aspect: rune_gpu::TextureAspect::All },
        &bytes,
        rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) },
        rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    tex
}

fn texture(gpu: &Gpu, format: rune_gpu::TextureFormat, texel: impl Fn(u32, u32) -> Vec<u8>) -> rune_gpu::Texture {
    texture_sized(gpu, W, H, format, |x, y| {
        let px = texel(x, y);
        [px[0], px[1], px[2], px[3]]
    })
}

fn read(gpu: &Gpu, tex: &rune_gpu::Texture) -> Vec<u8> {
    let padded = (W * 4).div_ceil(256) * 256;
    let buf = gpu.device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("readback"),
        size: u64::from(padded * H),
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        rune_gpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: rune_gpu::Origin3d::ZERO, aspect: rune_gpu::TextureAspect::All },
        rune_gpu::TexelCopyBufferInfo { buffer: &buf, layout: rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: Some(H) } },
        rune_gpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
    );
    gpu.queue.submit([enc.finish()]);
    let slice = buf.slice(..);
    slice.map_async(rune_gpu::MapMode::Read, |_| {});
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
    let data = slice.get_mapped_range().expect("mapped");
    let out = (0..H as usize).flat_map(|y| data[y * padded as usize..y * padded as usize + (W * 4) as usize].to_vec()).collect();
    drop(data);
    buf.unmap();
    out
}

#[test]
fn glass_without_dispersion_matches_the_spectral_path() {
    let Some(gpu) = Gpu::test_headless() else { return };
    // An 8 px checker of two colours that differ in every channel, so any refraction or blur shows.
    let backdrop = texture(&gpu, FORMAT, |x, y| if (x / 8 + y / 8) % 2 == 0 { vec![255, 64, 0, 255] } else { vec![0, 128, 255, 255] });
    let fluence = texture(&gpu, FORMAT, |_, _| vec![0, 0, 0, 255]);
    let out = texture(&gpu, FORMAT, |_, _| vec![0, 0, 0, 255]);
    let (backdrop_view, fluence_view, out_view) =
        (backdrop.create_view(&Default::default()), fluence.create_view(&Default::default()), out.create_view(&Default::default()));
    let mut glass = GlassRenderer::new(&gpu.device, W, H, FORMAT);
    let mut render = |dispersion: f32| {
        let slab = Glass::rounded(16.0, 12.0, 64.0, 56.0, 14.0).thickness(24.0).bevel(12.0).dispersion(dispersion);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        glass.render(&gpu.device, &gpu.queue, &mut enc, &[slab], &[], GlassSettings::default(), &backdrop_view, &fluence_view, &out_view);
        gpu.queue.submit([enc.finish()]);
        read(&gpu, &out)
    };
    let one_ray = render(0.0);
    // Just past the cutoff: eight wavelengths, all but on the same path.
    let spectral = render(2e-5);
    let fringed = render(0.03);
    let max_diff = |a: &[u8], b: &[u8]| a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
    assert!(max_diff(&one_ray, &fringed) > 8, "the scene doesn't show dispersion, so it can't tell the paths apart");
    let diff = max_diff(&one_ray, &spectral);
    assert!(diff <= 2, "glass without dispersion drifted from the spectral path by {diff}/255");
}

fn render_flat_frost(gpu: &Gpu, w: u32, h: u32, frost: f32, thickness: f32, texel: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
    let backdrop = texture_sized(gpu, w, h, FORMAT, texel);
    let fluence = texture_sized(gpu, w, h, FORMAT, |_, _| [0, 0, 0, 255]);
    let target = Offscreen::with_format(&gpu.device, w, h, FORMAT);
    let (backdrop_view, fluence_view) = (backdrop.create_view(&Default::default()), fluence.create_view(&Default::default()));
    let mut glass = GlassRenderer::new(&gpu.device, w, h, FORMAT);
    // Flat, non-refracting (ior = 1.0), unlit full-frame slab so output directly equals `ui_at(p, radius)`.
    let slab = Glass::rounded(-16.0, -16.0, w as f32 + 32.0, h as f32 + 32.0, 0.0)
        .thickness(thickness)
        .bevel(1.0)
        .gap(0.0)
        .dome(0.0)
        .ior(1.0)
        .dispersion(0.0)
        .frost(frost)
        .tint([0.0; 3])
        .rim_glow(0.0);
    let settings = GlassSettings { env: 0.0, shadow: 0.0, shadow_offset: [0.0, 0.0], shadow_blur: 0.0, caustic: 0.0 };
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    glass.render(&gpu.device, &gpu.queue, &mut enc, &[slab], &[], settings, &backdrop_view, &fluence_view, &target.view);
    target.copy(&mut enc);
    gpu.queue.submit([enc.finish()]);
    target.read(&gpu.device)
}

#[test]
fn glass_pyramid_preserves_symmetry_and_edges_on_odd_mips() {
    let Some(gpu) = Gpu::test_headless() else { return };
    // Cases spanning odd targets, div_ceil(2) mip 0 overshoot, and 16:9 odd inner mips (80x45 -> 40x22 -> 20x11 -> 10x5).
    for &(w, h, stripe, frost, thickness) in &[
        (101u32, 77u32, 8u32, 1.0f32, 40.0f32),
        (101, 77, 8, 0.35, 0.0),
        (127, 95, 10, 1.0, 140.0),
        (127, 95, 8, 0.35, 0.0),
        (160, 90, 10, 1.0, 80.0),
    ] {
        // R = left stripe, G = right stripe (horizontal mirrors).
        let horiz = render_flat_frost(&gpu, w, h, frost, thickness, |x, _| {
            [if x < stripe { 255 } else { 0 }, if x >= w - stripe { 255 } else { 0 }, 0, 255]
        });
        // R = top stripe, G = bottom stripe (vertical mirrors).
        let vert = render_flat_frost(&gpu, w, h, frost, thickness, |_, y| {
            [if y < stripe { 255 } else { 0 }, if y >= h - stripe { 255 } else { 0 }, 0, 255]
        });
        let (mut max_h, mut max_v, mut peak_l, mut peak_r, mut peak_t, mut peak_b) = (0u8, 0u8, 0u8, 0u8, 0u8, 0u8);
        for y in 0..h as usize {
            for x in 0..w as usize {
                let i = (y * w as usize + x) * 4;
                let mx = (y * w as usize + (w as usize - 1 - x)) * 4;
                let my = ((h as usize - 1 - y) * w as usize + x) * 4;
                let (l, r) = (horiz[i], horiz[mx + 1]);
                let (t, b) = (vert[i], vert[my + 1]);
                max_h = max_h.max(l.abs_diff(r));
                max_v = max_v.max(t.abs_diff(b));
                peak_l = peak_l.max(l);
                peak_r = peak_r.max(r);
                peak_t = peak_t.max(t);
                peak_b = peak_b.max(b);
            }
        }
        assert!(peak_l >= 30 && peak_r >= 30, "{w}x{h} (frost={frost}, t={thickness}): horizontal stripe missing (L={peak_l}, R={peak_r})");
        assert!(peak_t >= 30 && peak_b >= 30, "{w}x{h} (frost={frost}, t={thickness}): vertical stripe missing (T={peak_t}, B={peak_b})");
        assert!(max_h <= 2, "{w}x{h} (frost={frost}, t={thickness}): horizontal pyramid drift {max_h}/255 (L={peak_l}, R={peak_r})");
        assert!(max_v <= 2, "{w}x{h} (frost={frost}, t={thickness}): vertical pyramid drift {max_v}/255 (T={peak_t}, B={peak_b})");
    }
}

#[test]
fn glass_pyramid_keeps_even_dimension_parity() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (w, h, stripe) = (64u32, 64u32, 8u32);
    let out = render_flat_frost(&gpu, w, h, 1.0, 40.0, |x, y| {
        [
            if x < stripe { 255 } else { 0 },
            if x >= w - stripe { 255 } else { 0 },
            if y >= h - stripe { 255 } else { 0 },
            255,
        ]
    });
    let (mut max_h, mut max_tr, mut peak) = (0u8, 0u8, 0u8);
    for y in 0..h as usize {
        for x in 0..w as usize {
            let i = (y * w as usize + x) * 4;
            let mx = (y * w as usize + (w as usize - 1 - x)) * 4;
            let tr = (x * w as usize + y) * 4;
            max_h = max_h.max(out[i].abs_diff(out[mx + 1]));
            max_tr = max_tr.max(out[i + 1].abs_diff(out[tr + 2]));
            peak = peak.max(out[i]);
        }
    }
    assert!((88..=98).contains(&peak), "64x64 even pyramid peak changed unexpectedly: {peak}/255 (expected ~93)");
    assert!(max_h <= 1, "64x64 even pyramid horizontal asymmetry: {max_h}/255");
    assert!(max_tr <= 1, "64x64 even pyramid transpose asymmetry: {max_tr}/255");
}

fn unlit_glass_settings() -> GlassSettings {
    // Keep shadow_blur > 0 so `smoothstep(-blur, blur * 1.6, ds)` stays well-defined when shadow = 0.
    GlassSettings { env: 0.0, shadow: 0.0, shadow_offset: [0.0, 0.0], shadow_blur: 1.0, caustic: 0.0 }
}

fn tinted_flat_slab(x: f32, y: f32, w: f32, h: f32, target_rgb: [u8; 3]) -> Glass {
    const THICKNESS: f32 = 10.0;
    let absorb = target_rgb.map(|c| {
        if c == 0 {
            2.0
        } else {
            -(f32::from(c) / 255.0).ln() / THICKNESS
        }
    });
    Glass::rounded(x, y, w, h, 0.0)
        .thickness(THICKNESS)
        .bevel(1.0)
        .gap(0.0)
        .dome(0.0)
        .ior(1.0)
        .dispersion(0.0)
        .frost(0.0)
        .tint(absorb)
        .rim_glow(0.0)
}

fn pixel_at(img: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * w + x) * 4) as usize;
    [img[i], img[i + 1], img[i + 2], img[i + 3]]
}

#[test]
fn glass_grows_beyond_eight_slabs_preserving_order_and_clearing_on_shrink() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let backdrop = texture_sized(&gpu, W, H, FORMAT, |_, _| [255, 255, 255, 255]);
    let fluence = texture_sized(&gpu, W, H, FORMAT, |_, _| [0, 0, 0, 255]);
    let target = Offscreen::with_format(&gpu.device, W, H, FORMAT);
    let (backdrop_view, fluence_view) = (backdrop.create_view(&Default::default()), fluence.create_view(&Default::default()));
    let mut renderer = GlassRenderer::new(&gpu.device, W, H, FORMAT);
    assert!(renderer.max_glass() >= 12, "device max_glass too small: {}", renderer.max_glass());
    assert_eq!(renderer.glass_capacity(), 8);

    // 4x3 grid of 12 pairwise-disjoint 16x16 slabs with 6 px gaps, each tinted distinctly.
    let mut slabs = Vec::with_capacity(12);
    let mut probes = Vec::with_capacity(12);
    for row in 0..3u32 {
        for col in 0..4u32 {
            let k = (row * 4 + col) as u8;
            let x = 6 + col * 22;
            let y = 10 + row * 22;
            let rgb = [255 - k * 18, 0, 20 + k * 18];
            slabs.push(tinted_flat_slab(x as f32, y as f32, 16.0, 16.0, rgb));
            probes.push((x + 8, y + 8, rgb));
        }
    }

    let draw = |renderer: &mut GlassRenderer, input: &[Glass]| -> Vec<u8> {
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer
            .try_render(&gpu.device, &gpu.queue, &mut enc, input, &[], unlit_glass_settings(), &backdrop_view, &fluence_view, &target.view)
            .expect("try_render should grow slab storage buffer");
        target.copy(&mut enc);
        gpu.queue.submit([enc.finish()]);
        target.read(&gpu.device)
    };

    let forward = draw(&mut renderer, &slabs);
    assert_eq!(renderer.glass_capacity(), 16);
    for (k, &(cx, cy, rgb)) in probes.iter().enumerate() {
        let px = pixel_at(&forward, W, cx, cy);
        assert!(
            px[0].abs_diff(rgb[0]) <= 2 && px[1] <= 2 && px[2].abs_diff(rgb[2]) <= 2,
            "slab {k} at ({cx}, {cy}): expected {rgb:?}, got {px:?}"
        );
    }
    for (gx, gy) in [(2, 2), (25, 18), (47, 40), (93, 77)] {
        let px = pixel_at(&forward, W, gx, gy);
        assert!(px[0] >= 254 && px[1] >= 254 && px[2] >= 254, "gap ({gx}, {gy}) tinted unexpectedly: {px:?}");
    }

    // Reordering non-overlapping slabs must render the same frame with zero extra growth.
    let mut reversed = slabs.clone();
    reversed.reverse();
    let rev_img = draw(&mut renderer, &reversed);
    assert_eq!(renderer.glass_capacity(), 16);
    let max_diff = forward.iter().zip(&rev_img).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
    assert!(max_diff <= 1, "reordering 12 non-overlapping slabs drifted by {max_diff}/255");

    // Shrinking back to 2 slabs reuses capacity without leaking stale entries from slots 2..12.
    let shrunk = draw(&mut renderer, &slabs[..2]);
    assert_eq!(renderer.glass_capacity(), 16);
    for (k, &(cx, cy, rgb)) in probes.iter().enumerate() {
        let px = pixel_at(&shrunk, W, cx, cy);
        if k < 2 {
            assert!(
                px[0].abs_diff(rgb[0]) <= 2 && px[1] <= 2 && px[2].abs_diff(rgb[2]) <= 2,
                "kept slab {k}: expected {rgb:?}, got {px:?}"
            );
        } else {
            assert!(px[0] >= 254 && px[1] >= 254 && px[2] >= 254, "stale slab {k} leaked after shrink: {px:?}");
        }
    }

    // Overlapping slabs past the eighth obey slice painter's order (later index wins).
    let mut stacked = slabs[..8].to_vec();
    stacked.push(tinted_flat_slab(20.0, 54.0, 32.0, 16.0, [255, 0, 0]));
    stacked.push(tinted_flat_slab(20.0, 54.0, 32.0, 16.0, [0, 0, 255]));
    let blue_top = draw(&mut renderer, &stacked);
    let px = pixel_at(&blue_top, W, 36, 62);
    assert!(px[0] <= 2 && px[1] <= 2 && px[2] >= 253, "expected 10th (blue) slab over 9th (red), got {px:?}");
    stacked.swap(8, 9);
    let red_top = draw(&mut renderer, &stacked);
    let px = pixel_at(&red_top, W, 36, 62);
    assert!(px[0] >= 253 && px[1] <= 2 && px[2] <= 2, "expected swapped 10th (red) slab over 9th (blue), got {px:?}");
}

#[test]
fn glass_grows_beyond_thirty_two_lights_without_dropping_tail() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let backdrop = texture_sized(&gpu, W, H, FORMAT, |_, _| [0, 0, 0, 255]);
    let fluence = texture_sized(&gpu, W, H, FORMAT, |_, _| [0, 0, 0, 255]);
    let target = Offscreen::with_format(&gpu.device, W, H, FORMAT);
    let (backdrop_view, fluence_view) = (backdrop.create_view(&Default::default()), fluence.create_view(&Default::default()));
    let mut renderer = GlassRenderer::new(&gpu.device, W, H, FORMAT);
    assert!(renderer.max_lights() >= 40, "device max_lights too small: {}", renderer.max_lights());
    assert_eq!(renderer.light_capacity(), 32);

    // Flat reflective slab (ior = 1.5, frost = 0.5, zt = 10) over black so output equals pure GGX spec.
    let slab = Glass::rounded(8.0, 8.0, 80.0, 64.0, 0.0)
        .thickness(10.0)
        .bevel(1.0)
        .gap(0.0)
        .dome(0.0)
        .ior(1.5)
        .dispersion(0.0)
        .frost(0.5)
        .tint([0.0; 3])
        .rim_glow(0.0);

    // Every light adds r = 6 (~3.8/255 each -> ~121 for 32, ~152 for 40); lights 32 & 39 carry unique G/B (~158).
    let mut lights: Vec<GlassLight> = (0..40)
        .map(|_| GlassLight { pos: [48.5, 40.5, 20.0, 5.0], color: [6.0, 0.0, 0.0, 0.0] })
        .collect();
    lights[32].color[1] = 250.0;
    lights[39].color[2] = 250.0;

    let draw = |renderer: &mut GlassRenderer, ls: &[GlassLight]| -> [u8; 4] {
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer
            .try_render(&gpu.device, &gpu.queue, &mut enc, &[slab], ls, unlit_glass_settings(), &backdrop_view, &fluence_view, &target.view)
            .expect("try_render should grow light storage buffer");
        target.copy(&mut enc);
        gpu.queue.submit([enc.finish()]);
        let img = target.read(&gpu.device);
        pixel_at(&img, W, 48, 40)
    };

    let all_40 = draw(&mut renderer, &lights);
    assert_eq!(renderer.light_capacity(), 64);
    assert!((144..=160).contains(&all_40[0]), "expected all 40 red lights (~152/255), got {all_40:?}");
    assert!((150..=166).contains(&all_40[1]), "expected 33rd green light (~158/255), got {all_40:?}");
    assert!((150..=166).contains(&all_40[2]), "expected 40th blue light (~158/255), got {all_40:?}");

    // Reordering lights preserves accumulated specular without reallocating.
    let mut reversed = lights.clone();
    reversed.reverse();
    let rev_40 = draw(&mut renderer, &reversed);
    assert_eq!(renderer.light_capacity(), 64);
    for c in 0..3 {
        assert!(all_40[c].abs_diff(rev_40[c]) <= 1, "reordering 40 lights drifted channel {c}: {all_40:?} vs {rev_40:?}");
    }

    // Shrinking to the first 32 drops the 33rd/40th markers and leaves no stale tail highlights.
    let first_32 = draw(&mut renderer, &lights[..32]);
    assert_eq!(renderer.light_capacity(), 64);
    assert!((114..=128).contains(&first_32[0]), "expected 32 red lights (~121/255), got {first_32:?}");
    assert!(all_40[0] > first_32[0] + 20, "40 lights should exceed 32 lights: {all_40:?} vs {first_32:?}");
    assert_eq!(first_32[1], 0, "stale 33rd light leaked after shrinking to 32: {first_32:?}");
    assert_eq!(first_32[2], 0, "stale 40th light leaked after shrinking to 32: {first_32:?}");

    // Shrinking to zero lights turns specular completely off.
    let none = draw(&mut renderer, &[]);
    assert_eq!([none[0], none[1], none[2]], [0, 0, 0], "stale lights leaked with empty slice: {none:?}");
}

#[cfg(feature = "test-gpu-counters")]
#[test]
fn glass_steady_frame_after_growth_makes_no_bind_groups() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let backdrop = texture_sized(&gpu, W, H, FORMAT, |_, _| [0, 0, 0, 255]);
    let fluence = texture_sized(&gpu, W, H, FORMAT, |_, _| [0, 0, 0, 255]);
    let target = Offscreen::with_format(&gpu.device, W, H, FORMAT);
    let (backdrop_view, fluence_view) = (backdrop.create_view(&Default::default()), fluence.create_view(&Default::default()));
    let mut renderer = GlassRenderer::new(&gpu.device, W, H, FORMAT);
    let slabs: Vec<Glass> = (0..12).map(|k| tinted_flat_slab((k * 6) as f32, 8.0, 12.0, 12.0, [200, 0, 100])).collect();
    let lights: Vec<GlassLight> = (0..40)
        .map(|_| GlassLight { pos: [48.5, 40.5, 20.0, 5.0], color: [2.0, 0.0, 0.0, 0.0] })
        .collect();

    for _ in 0..2 {
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.render(&gpu.device, &gpu.queue, &mut enc, &slabs, &lights, unlit_glass_settings(), &backdrop_view, &fluence_view, &target.view);
        gpu.queue.submit([enc.finish()]);
        gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
    }
    assert_eq!(renderer.glass_capacity(), 16);
    assert_eq!(renderer.light_capacity(), 64);

    let idle = gpu.device.get_internal_counters().hal.bind_groups.read();
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.render(&gpu.device, &gpu.queue, &mut enc, &slabs, &lights, unlit_glass_settings(), &backdrop_view, &fluence_view, &target.view);
    assert_eq!(
        gpu.device.get_internal_counters().hal.bind_groups.read(),
        idle,
        "recording a steady frame after growing glass/light buffers made bind groups"
    );
    gpu.queue.submit([enc.finish()]);
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
}
