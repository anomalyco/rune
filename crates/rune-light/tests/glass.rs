//! `glass.wgsl`'s one-ray path for glass without dispersion matches its eight-wavelength path. Skips when no
//! adapter is found and `RUNE_ALLOW_NO_GPU=1` is set.

use rune::render::Gpu;
use rune_light::{Glass, GlassRenderer, GlassSettings};

const W: u32 = 96;
const H: u32 = 80;
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

fn texture(gpu: &Gpu, format: wgpu::TextureFormat, texel: impl Fn(u32, u32) -> Vec<u8>) -> wgpu::Texture {
    let tex = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let bytes: Vec<u8> = (0..H).flat_map(|y| (0..W).map(move |x| (x, y))).flat_map(|(x, y)| texel(x, y)).collect();
    let row = bytes.len() as u32 / H;
    gpu.queue.write_texture(
        wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        &bytes,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(H) },
        wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
    );
    tex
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
