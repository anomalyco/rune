//! Windows D3D12 shared-texture import and 1:1 4:4:4 rendering tests for `AYUV` and `Y410`.

#![allow(unsafe_code)]

use super::*;
use crate::native_surface::gpu_tests::{Gpu, draw, pixel};
use crate::native_surface::transfer_tests::render_into;
use crate::native_surface::{
    ColorGamut, ColorInfo, Format, Matrix, NativeSurface, SurfaceRenderer, Transfer,
    nv12_reference, p010_reference,
};
use rune_gpu::win_com::{
    D3D12_HEAP_FLAG_SHARED, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC,
    D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
    D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON, D3D12_TEXTURE_LAYOUT_UNKNOWN,
    DXGI_FORMAT, DXGI_FORMAT_AYUV, DXGI_FORMAT_Y410, DXGI_SAMPLE_DESC,
};

fn srgb_u8(x: f32) -> u8 {
    let x = if x <= 0.0031308 { x * 12.92 } else { 1.055 * x.powf(1.0 / 2.4) - 0.055 };
    (x.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn try_make_shared_d3d12_tex(
    device: &rune_gpu::Device,
    width: u32,
    height: u32,
    dxgi_format: DXGI_FORMAT,
) -> Option<ID3D12Resource> {
    let raw = device.try_raw_d3d12_device()?;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    for flags in [D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS, D3D12_RESOURCE_FLAG_NONE] {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: u64::from(width),
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: dxgi_format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: flags,
        };
        let mut resource: Option<ID3D12Resource> = None;
        // SAFETY: valid descriptors and out-pointer on live D3D12 device.
        if unsafe {
            raw.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_SHARED,
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut resource,
            )
        }
        .is_ok()
            && let Some(res) = resource
        {
            return Some(res);
        }
    }
    None
}

fn upload_and_transition_common(
    gpu: &Gpu,
    resource: &ID3D12Resource,
    width: u32,
    height: u32,
    tex_format: rune_gpu::TextureFormat,
    bytes: &[u8],
) {
    let desc = rune_gpu::TextureDescriptor {
        label: Some("producer_444_yuv"),
        size: rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: tex_format,
        usage: rune_gpu::TextureUsages::COPY_DST | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    };
    let wrapped =
        gpu.device.texture_from_d3d12(resource.clone(), &desc, D3D12_RESOURCE_STATE_COMMON);
    gpu.queue.write_texture(
        wrapped.as_image_copy(),
        bytes,
        rune_gpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width * 4),
            rows_per_image: None,
        },
        desc.size,
    );
    let mut enc = gpu
        .device
        .create_command_encoder(&rune_gpu::CommandEncoderDescriptor { label: Some("to common") });
    enc.transition_resources(
        std::iter::empty(),
        std::iter::once(rune_gpu::TextureTransition {
            texture: &wrapped,
            selector: None,
            state: rune_gpu::TextureUses::PRESENT,
        }),
    );
    gpu.queue.submit(std::iter::once(enc.finish()));
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
}

#[test]
fn shared_d3d12_ayuv_and_y410_odd_frames_render_full_chroma_and_ignore_alpha() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    let (w, h) = (6u32, 5u32);
    let color = ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Srgb, gamut: ColorGamut::Srgb };
    let mut renderer = SurfaceRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba8Unorm);
    let surface = NativeSurface::new();
    let mut id = 1u64;

    if gpu.device.features().contains(rune_gpu::Features::TEXTURE_FORMAT_AYUV)
        && let Some(res) = try_make_shared_d3d12_tex(&gpu.device, w, h, DXGI_FORMAT_AYUV)
    {
        // Alternating 1-px equal-luma columns: [V, U, Y, A] with A=0 (must render opaque).
        let cols = [(128u8, 80u8, 200u8), (128u8, 200u8, 80u8)];
        let mut bytes = Vec::with_capacity((w * h * 4) as usize);
        for _y in 0..h {
            for x in 0..w {
                let (y, u, v) = cols[(x % 2) as usize];
                bytes.extend_from_slice(&[v, u, y, 0]);
            }
        }
        upload_and_transition_common(&gpu, &res, w, h, rune_gpu::TextureFormat::AYUV, &bytes);
        for (full_range, expected_fmt) in [(false, Format::AyuvVideo), (true, Format::AyuvFull)] {
            let shared = SharedTexture::from_d3d12_resource(&res, 0)
                .unwrap()
                .with_full_range(full_range)
                .with_color(color);
            assert_eq!(shared.format(), expected_fmt);
            surface.push_shared(shared, id).unwrap();
            id += 1;
            let out = render_into(
                &gpu,
                &mut renderer,
                &[draw(&surface, [0.0, 0.0, w as f32, h as f32])],
                (w, h),
                rune_gpu::TextureFormat::Rgba8Unorm,
            );
            assert_eq!(surface.last_error(), None);
            for x in 0..w {
                let (y, u, v) = cols[(x % 2) as usize];
                let want = nv12_reference(y, u, v, expected_fmt, color).map(srgb_u8);
                let got = pixel(&out, w, x, 2);
                assert_eq!(got[3], 255, "AYUV {expected_fmt:?} x={x} alpha must be opaque");
                for c in 0..3 {
                    assert!(
                        got[c].abs_diff(want[c]) <= 2,
                        "AYUV {expected_fmt:?} x={x} ch={c}: got {got:?}, want {want:?}"
                    );
                }
            }
            assert_ne!(pixel(&out, w, 0, 2), pixel(&out, w, 1, 2));
        }
    }

    if gpu.device.features().contains(rune_gpu::Features::TEXTURE_FORMAT_Y410)
        && let Some(res) = try_make_shared_d3d12_tex(&gpu.device, w, h, DXGI_FORMAT_Y410)
    {
        // Alternating 1-px equal-luma columns: LE u32 U10 | (Y10 << 10) | (V10 << 20) | (A2 << 30).
        let cols = [(512u16, 320u16, 800u16), (512u16, 800u16, 320u16)];
        let mut bytes = Vec::with_capacity((w * h * 4) as usize);
        for _y in 0..h {
            for x in 0..w {
                let (y, u, v) = cols[(x % 2) as usize];
                let word = u32::from(u) | (u32::from(y) << 10) | (u32::from(v) << 20);
                bytes.extend_from_slice(&word.to_le_bytes());
            }
        }
        upload_and_transition_common(&gpu, &res, w, h, rune_gpu::TextureFormat::Y410, &bytes);
        for (full_range, expected_fmt, ref_fmt) in [
            (false, Format::Y410Video, Format::P010Video),
            (true, Format::Y410Full, Format::P010Full),
        ] {
            let shared = SharedTexture::from_d3d12_resource(&res, 0)
                .unwrap()
                .with_full_range(full_range)
                .with_color(color);
            assert_eq!(shared.format(), expected_fmt);
            surface.push_shared(shared, id).unwrap();
            id += 1;
            let out = render_into(
                &gpu,
                &mut renderer,
                &[draw(&surface, [0.0, 0.0, w as f32, h as f32])],
                (w, h),
                rune_gpu::TextureFormat::Rgba8Unorm,
            );
            assert_eq!(surface.last_error(), None);
            for x in 0..w {
                let (y, u, v) = cols[(x % 2) as usize];
                let want = p010_reference(y << 6, u << 6, v << 6, ref_fmt, color).map(srgb_u8);
                let got = pixel(&out, w, x, 2);
                assert_eq!(got[3], 255, "Y410 {expected_fmt:?} x={x} alpha must be opaque");
                for c in 0..3 {
                    assert!(
                        got[c].abs_diff(want[c]) <= 2,
                        "Y410 {expected_fmt:?} x={x} ch={c}: got {got:?}, want {want:?}"
                    );
                }
            }
            assert_ne!(pixel(&out, w, 0, 2), pixel(&out, w, 1, 2));
        }
    }
}
