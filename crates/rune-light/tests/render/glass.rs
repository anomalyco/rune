//! `glass.wgsl`'s one-ray path for glass without dispersion matches its eight-wavelength path. Skips when no
//! adapter is found and `RUNE_ALLOW_NO_GPU=1` is set.

use rune::render::{Gpu, Offscreen};
use rune_light::{Glass, GlassRenderer, GlassSettings};

const W: u32 = 96;
const H: u32 = 80;
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

fn texture_sized(gpu: &Gpu, w: u32, h: u32, format: wgpu::TextureFormat, texel: impl Fn(u32, u32) -> [u8; 4]) -> wgpu::Texture {
    let tex = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let bytes: Vec<u8> = (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).flat_map(|(x, y)| texel(x, y)).collect();
    gpu.queue.write_texture(
        wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        &bytes,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) },
        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    tex
}

fn texture(gpu: &Gpu, format: wgpu::TextureFormat, texel: impl Fn(u32, u32) -> Vec<u8>) -> wgpu::Texture {
    texture_sized(gpu, W, H, format, |x, y| {
        let px = texel(x, y);
        [px[0], px[1], px[2], px[3]]
    })
}

fn read(gpu: &Gpu, tex: &wgpu::Texture) -> Vec<u8> {
    let padded = (W * 4).div_ceil(256) * 256;
    let buf = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("readback"),
        size: u64::from(padded * H),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: Some(H) } },
        wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
    );
    gpu.queue.submit([enc.finish()]);
    let slice = buf.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    gpu.device.poll(wgpu::PollType::wait_indefinitely()).expect("poll");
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
