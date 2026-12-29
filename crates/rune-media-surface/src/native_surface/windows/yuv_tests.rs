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
    D3D12_FENCE_FLAG_NONE, DXGI_FORMAT, DXGI_FORMAT_AYUV, DXGI_FORMAT_P010, DXGI_FORMAT_Y410,
    DXGI_SAMPLE_DESC,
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

#[cfg(feature = "dx12-backend")]
#[test]
fn import_decoded_p010_wraps_r16_rg16_and_renders_hdr_pq() {
    let Some(gpu) = Gpu::headless_wgpu() else {
        return;
    };
    let Some(raw) = gpu.device.try_raw_d3d12_device() else {
        return;
    };
    let (w, h) = (16u32, 16u32);
    let Some(resource) = try_make_shared_d3d12_tex(&gpu.device, w, h, DXGI_FORMAT_P010) else {
        return;
    };

    // Write a 10-bit left-aligned neutral PQ highlight (Y10 = 700, Cb10 = Cr10 = 512) into both planes.
    let y_val = 700u16 << 6;
    let c_val = 512u16 << 6;
    let y_bytes: Vec<u8> = std::iter::repeat_n(y_val, (w * h) as usize)
        .flat_map(u16::to_le_bytes)
        .collect();
    let uv_bytes: Vec<u8> = std::iter::repeat_n(c_val, (w * h / 2) as usize)
        .flat_map(u16::to_le_bytes)
        .collect();
    let p0_desc = rune_gpu::TextureDescriptor {
        label: Some("p010_y"),
        size: rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: rune_gpu::TextureFormat::R16Unorm,
        usage: rune_gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    };
    let p1_desc = rune_gpu::TextureDescriptor {
        label: Some("p010_uv"),
        size: rune_gpu::Extent3d { width: w / 2, height: h / 2, depth_or_array_layers: 1 },
        format: rune_gpu::TextureFormat::Rg16Unorm,
        ..p0_desc
    };
    let p0 = gpu.device.texture_from_d3d12_plane(resource.clone(), &p0_desc, D3D12_RESOURCE_STATE_COMMON, 0);
    let p1 = gpu.device.texture_from_d3d12_plane(resource.clone(), &p1_desc, D3D12_RESOURCE_STATE_COMMON, 1);
    gpu.queue.write_texture(
        p0.as_image_copy(),
        &y_bytes,
        rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 2), rows_per_image: None },
        p0_desc.size,
    );
    gpu.queue.write_texture(
        p1.as_image_copy(),
        &uv_bytes,
        rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 2), rows_per_image: None },
        p1_desc.size,
    );
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    enc.transition_resources(
        std::iter::empty(),
        [&p0, &p1].into_iter().map(|texture| rune_gpu::TextureTransition {
            texture,
            selector: None,
            state: rune_gpu::TextureUses::PRESENT,
        }),
    );
    gpu.queue.submit(std::iter::once(enc.finish()));
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();

    // SAFETY: plain non-shared fences on the live D3D12 device; `ready` is pre-signaled to 1.
    let (ready, release) = unsafe {
        let ready: ID3D12Fence = raw.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        ready.Signal(1).unwrap();
        let release: ID3D12Fence = raw.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        (ready, release)
    };
    let fences = Arc::new(VideoFences { ready, release });
    let planes = Arc::new(DecodedPlanes {
        resource: resource.clone(),
        size: [w, h],
        format: Format::P010Video,
        crop: None,
        fences: Some(fences.clone()),
        d3d12_sync: None,
        device: raw.as_raw() as usize,
    });
    let mut importer = Importer::new(&gpu.device).unwrap();
    let textures = importer.import_decoded(&gpu.queue, &planes, 1).unwrap();
    assert_eq!(textures[0].format(), rune_gpu::TextureFormat::R16Unorm);
    assert_eq!(textures[1].format(), rune_gpu::TextureFormat::Rg16Unorm);

    // Non-biplanar formats are rejected cleanly.
    let bad = Arc::new(DecodedPlanes {
        resource,
        size: [w, h],
        format: Format::Bgra,
        crop: None,
        fences: Some(fences),
        d3d12_sync: None,
        device: raw.as_raw() as usize,
    });
    assert!(importer.import_decoded(&gpu.queue, &bad, 1).is_err());

    let color = ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Pq, gamut: ColorGamut::Bt2020 };
    let mut renderer = SurfaceRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba8Unorm);
    let surface = NativeSurface::new();
    let mut render_peak = |id: u64, fmt: Format, peak: Option<f32>| {
        surface.push_decoded(planes.clone(), 1, id, fmt, color, peak, Orient::UP);
        let out = render_into(
            &gpu,
            &mut renderer,
            &[draw(&surface, [0.0, 0.0, w as f32, h as f32])],
            (w, h),
            rune_gpu::TextureFormat::Rgba8Unorm,
        );
        assert_eq!(surface.last_error(), None);
        pixel(&out, w, 4, 4)
    };
    let low_peak = render_peak(1, Format::P010Video, Some(1000.0));
    let high_peak = render_peak(2, Format::P010Video, Some(4000.0));
    let full_range = render_peak(3, Format::P010Full, Some(1000.0));
    assert_eq!(low_peak[3], 255);
    // Higher content peak luminance rolls off the same PQ code value more strongly onto SDR.
    assert!(
        high_peak[0] < low_peak[0],
        "expected 4000-nit tone map ({high_peak:?}) darker than 1000-nit ({low_peak:?})"
    );
    // Limited-range Y10=700 maps above full-range Y10=700 (636/876 > 700/1023).
    assert!(
        low_peak[0] >= full_range[0],
        "expected limited-range ({low_peak:?}) >= full-range ({full_range:?})"
    );
    // Matches CPU BT.2390 SDR tone-mapped reference within 2 LSB.
    let lin = p010_reference(y_val, c_val, c_val, Format::P010Video, color);
    let want = crate::native_surface::tone_map_bt2390(lin, 1000.0, 1.0).map(srgb_u8);
    for c in 0..3 {
        assert!(
            low_peak[c].abs_diff(want[c]) <= 2,
            "P010 PQ ch={c}: got {low_peak:?}, want {want:?}"
        );
    }
}

#[cfg(feature = "dx12-backend")]
#[test]
fn import_decoded_d3d12_sync_and_crop_forwards_clean_aperture() {
    use rune_gpu::win_com::{DXGI_FORMAT_NV12, ID3D12CommandQueue};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MockSync {
        waits: Arc<AtomicUsize>,
        submits: Arc<AtomicUsize>,
        drops: Arc<AtomicUsize>,
    }
    impl D3d12SampleSync for MockSync {
        fn enqueue_ready_wait(&self, _queue: &ID3D12CommandQueue) -> Result<(), String> {
            self.waits.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn note_submitted(&self, _queue: &ID3D12CommandQueue) {
            self.submits.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl Drop for MockSync {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    let Some(gpu) = Gpu::headless_wgpu() else { return };
    let Some(raw) = gpu.device.try_raw_d3d12_device() else { return };
    let (w, h) = (16u32, 16u32);
    let Some(resource) = try_make_shared_d3d12_tex(&gpu.device, w, h, DXGI_FORMAT_NV12) else {
        return;
    };
    // Paint top 8 rows bright (Y=235) and bottom 8 padding rows dark (Y=16), neutral chroma.
    let mut y_bytes = vec![16u8; (w * h) as usize];
    y_bytes[..(w * 8) as usize].fill(235);
    let uv_bytes = vec![128u8; (w * h / 2) as usize];
    let p0_desc = rune_gpu::TextureDescriptor {
        label: Some("nv12_y"),
        size: rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: rune_gpu::TextureFormat::R8Unorm,
        usage: rune_gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    };
    let p1_desc = rune_gpu::TextureDescriptor {
        label: Some("nv12_uv"),
        size: rune_gpu::Extent3d { width: w / 2, height: h / 2, depth_or_array_layers: 1 },
        format: rune_gpu::TextureFormat::Rg8Unorm,
        ..p0_desc
    };
    let p0 = gpu.device.texture_from_d3d12_plane(resource.clone(), &p0_desc, D3D12_RESOURCE_STATE_COMMON, 0);
    let p1 = gpu.device.texture_from_d3d12_plane(resource.clone(), &p1_desc, D3D12_RESOURCE_STATE_COMMON, 1);
    gpu.queue.write_texture(p0.as_image_copy(), &y_bytes, rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w), rows_per_image: None }, p0_desc.size);
    gpu.queue.write_texture(p1.as_image_copy(), &uv_bytes, rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w), rows_per_image: None }, p1_desc.size);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    enc.transition_resources(
        std::iter::empty(),
        [&p0, &p1].into_iter().map(|texture| rune_gpu::TextureTransition { texture, selector: None, state: rune_gpu::TextureUses::PRESENT }),
    );
    gpu.queue.submit(std::iter::once(enc.finish()));
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();

    // Note: `ready` is intentionally left at 0 — direct D3D12 sync must NOT wait on `ready` or
    // signal `release`.
    // SAFETY: plain non-shared fences on the live D3D12 device.
    let (ready, release) = unsafe {
        let ready: ID3D12Fence = raw.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let release: ID3D12Fence = raw.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        (ready, release)
    };
    let waits = Arc::new(AtomicUsize::new(0));
    let submits = Arc::new(AtomicUsize::new(0));
    let drops = Arc::new(AtomicUsize::new(0));
    let sync: Arc<dyn D3d12SampleSync> = Arc::new(MockSync {
        waits: waits.clone(),
        submits: submits.clone(),
        drops: drops.clone(),
    });
    let fences = Arc::new(VideoFences { ready, release });
    let planes = Arc::new(DecodedPlanes {
        resource,
        size: [w, h],
        format: Format::Nv12Video,
        crop: Some(crate::frame::CropRect::new(0, 0, w, 8)),
        fences: Some(fences.clone()),
        d3d12_sync: Some(sync),
        device: raw.as_raw() as usize,
    });
    let mut renderer = SurfaceRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba8Unorm);
    let surface = NativeSurface::new();
    surface.push_decoded(planes, 99, 1, Format::Nv12Video, ColorInfo::default(), None, Orient::UP);
    let out = render_into(
        &gpu,
        &mut renderer,
        &[draw(&surface, [0.0, 0.0, w as f32, 8.0])],
        (w, 8),
        rune_gpu::TextureFormat::Rgba8Unorm,
    );
    assert_eq!(surface.last_error(), None);
    // Bottom row of the 16x8 output must sample the bright cropped region, not the dark padding.
    let bottom = pixel(&out, w, 8, 7);
    assert!(bottom[0] > 200, "expected bright cropped pixel, got {bottom:?}");
    assert_eq!(waits.load(Ordering::SeqCst), 1);
    assert!(submits.load(Ordering::SeqCst) >= 1);
    // SAFETY: plain read of the unused ring release fence.
    assert_eq!(unsafe { fences.release.GetCompletedValue() }, 0);
    // Still held while displayed on `surface` / cached in `renderer`.
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    surface.clear();
    drop(renderer);
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}
