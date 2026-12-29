//! Windows D3D12 opt-in `SharedTexture::direct_sample(true)` parity, sync, ring-reuse, and
//! fallback tests.

#![allow(unsafe_code)]

use super::*;
use crate::native_surface::gpu_tests::{Gpu, draw};
use crate::native_surface::transfer_tests::render_into_on;
use crate::native_surface::{
    ColorGamut, ColorInfo, Format, GpuFrame, Matrix, NativeSurface, ProducerFence,
    SurfaceImportPath, SurfaceImporter, SurfaceRenderer, Transfer,
};
use rune_gpu::win_com::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_FENCE_FLAG_SHARED,
    D3D11_RESOURCE_MISC_SHARED, D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX,
    D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D12_FENCE_FLAG_SHARED, D3D12_HEAP_FLAG_SHARED, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
    D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON, D3D12_TEXTURE_LAYOUT_UNKNOWN,
    DXGI_FORMAT, DXGI_FORMAT_AYUV, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_FORMAT_P010,
    DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC, ID3D11Device5, ID3D11DeviceContext4,
    ID3D11Fence,
};
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

static DIRECT_TEST_ID: AtomicU64 = AtomicU64::new(1);

fn unique_name(prefix: &str) -> String {
    let pid = std::process::id();
    let seq = DIRECT_TEST_ID.fetch_add(1, Ordering::Relaxed);
    format!("Local\\rune-direct-test-{prefix}-{pid}-{seq}")
}

struct NamedTex {
    name: String,
    resource: ID3D12Resource,
    handle: HANDLE,
}

impl Drop for NamedTex {
    fn drop(&mut self) {
        // SAFETY: uniquely owned NT handle from `CreateSharedHandle`.
        unsafe { CloseHandle(self.handle) };
    }
}

struct NamedFence {
    name: String,
    fence: ID3D12Fence,
    handle: HANDLE,
}

impl NamedFence {
    fn completed(&self) -> u64 {
        // SAFETY: plain read-only query on a live `ID3D12Fence`.
        unsafe { self.fence.GetCompletedValue() }
    }

    fn wait_for(&self, device: &rune_gpu::Device, target: u64, label: &str) {
        let deadline = rune_core::time::now() + Duration::from_secs(5);
        while self.completed() < target {
            device.poll(rune_gpu::PollType::Poll).ok();
            assert!(
                rune_core::time::now() < deadline,
                "{label}: fence stuck at {}, expected >= {target}",
                self.completed()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

impl Drop for NamedFence {
    fn drop(&mut self) {
        // SAFETY: uniquely owned NT handle from `CreateSharedHandle`.
        unsafe { CloseHandle(self.handle) };
    }
}

fn try_make_shared_d3d12(
    device: &rune_gpu::Device,
    width: u32,
    height: u32,
    array_size: u16,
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
            DepthOrArraySize: array_size,
            MipLevels: 1,
            Format: dxgi_format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: flags,
        };
        let mut resource: Option<ID3D12Resource> = None;
        // SAFETY: valid descriptors and out-pointer on a live D3D12 device.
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

fn make_named_tex(
    device: &rune_gpu::Device,
    prefix: &str,
    width: u32,
    height: u32,
    array_size: u16,
    dxgi_format: DXGI_FORMAT,
) -> NamedTex {
    let raw = device.try_raw_d3d12_device().expect("DX12 backend");
    let resource = try_make_shared_d3d12(device, width, height, array_size, dxgi_format)
        .expect("CreateCommittedResource shared");
    let name = unique_name(prefix);
    // SAFETY: creates a named shared NT handle for the live resource.
    let handle = unsafe {
        raw.CreateSharedHandle(&resource, None, GENERIC_ALL, Some(wide_nul(&name).as_ptr()))
    }
    .expect("CreateSharedHandle texture");
    NamedTex { name, resource, handle }
}

fn make_named_fence(device: &rune_gpu::Device, prefix: &str) -> NamedFence {
    let raw = device.try_raw_d3d12_device().expect("DX12 backend");
    // SAFETY: creates a shared fence initialized to 0 on a live D3D12 device.
    let fence: ID3D12Fence =
        unsafe { raw.CreateFence(0, D3D12_FENCE_FLAG_SHARED) }.expect("CreateFence shared");
    let name = unique_name(prefix);
    // SAFETY: creates a named shared NT handle for the live fence.
    let handle =
        unsafe { raw.CreateSharedHandle(&fence, None, GENERIC_ALL, Some(wide_nul(&name).as_ptr())) }
            .expect("CreateSharedHandle fence");
    NamedFence { name, fence, handle }
}

#[allow(clippy::too_many_arguments)]
fn upload_plane_to_common(
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    resource: &ID3D12Resource,
    width: u32,
    height: u32,
    plane: u32,
    tex_format: rune_gpu::TextureFormat,
    bytes_per_row: u32,
    bytes: &[u8],
) {
    let desc = rune_gpu::TextureDescriptor {
        label: Some("direct_test_upload"),
        size: rune_gpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: tex_format,
        usage: rune_gpu::TextureUsages::COPY_DST | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    };
    let wrapped =
        device.texture_from_d3d12_plane(resource.clone(), &desc, D3D12_RESOURCE_STATE_COMMON, plane);
    queue.write_texture(
        wrapped.as_image_copy(),
        bytes,
        rune_gpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(bytes_per_row),
            rows_per_image: None,
        },
        desc.size,
    );
    let mut enc = device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor {
        label: Some("direct_test_to_common"),
    });
    enc.transition_resources(
        std::iter::empty(),
        std::iter::once(rune_gpu::TextureTransition {
            texture: &wrapped,
            selector: None,
            state: rune_gpu::TextureUses::PRESENT,
        }),
    );
    queue.submit([enc.finish()]);
    device
        .poll(rune_gpu::PollType::wait_indefinitely())
        .expect("poll upload");
}

#[allow(clippy::too_many_arguments)]
fn render_pair_and_assert_parity(
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    size: (u32, u32),
    target_format: rune_gpu::TextureFormat,
    edr_headroom: f32,
    make_frame: impl Fn(bool) -> SharedTexture,
    use_gpu_frame: bool,
    label: &str,
) {
    let (w, h) = size;
    let rect = [0.0, 0.0, w as f32, h as f32];

    let mut copy_renderer = SurfaceRenderer::new(device, target_format);
    copy_renderer.set_edr_headroom(edr_headroom);
    let copy_surface = NativeSurface::new();
    let copy_released = Arc::new(AtomicUsize::new(0));
    let cr = copy_released.clone();
    let cf = make_frame(false).on_release(move || {
        cr.fetch_add(1, Ordering::SeqCst);
    });
    assert!(!cf.is_direct_sample());
    copy_surface.push_shared(cf, 1).unwrap();
    let copy_out = render_into_on(
        device,
        queue,
        &mut copy_renderer,
        &[draw(&copy_surface, rect)],
        size,
        target_format,
    );
    assert_eq!(copy_surface.last_import_path(), Some(SurfaceImportPath::Copy), "{label}: copy path");
    assert_eq!(copy_released.load(Ordering::SeqCst), 1, "{label}: copy releases after copy");
    assert_eq!(
        copy_renderer.windows_importer().unwrap().copies_encoded_count(),
        1,
        "{label}: default path must copy"
    );

    let mut direct_renderer = SurfaceRenderer::new(device, target_format);
    direct_renderer.set_edr_headroom(edr_headroom);
    let direct_surface = NativeSurface::new();
    let direct_released = Arc::new(AtomicUsize::new(0));
    let dr = direct_released.clone();
    let df = make_frame(true);
    assert!(df.is_direct_sample());
    if use_gpu_frame {
        let gf = GpuFrame::from(df).on_release(move || {
            dr.fetch_add(1, Ordering::SeqCst);
        });
        direct_surface.push_gpu_frame(gf, 1).unwrap();
    } else {
        direct_surface
            .push_shared(
                df.on_release(move || {
                    dr.fetch_add(1, Ordering::SeqCst);
                }),
                1,
            )
            .unwrap();
    }
    let direct_out = render_into_on(
        device,
        queue,
        &mut direct_renderer,
        &[draw(&direct_surface, rect)],
        size,
        target_format,
    );
    let imp = direct_renderer.windows_importer().unwrap();
    assert_eq!(direct_surface.last_import_path(), Some(SurfaceImportPath::Direct), "{label}: direct path");
    assert_eq!(imp.copies_encoded_count(), 0, "{label}: direct path must not copy");
    assert!(imp.copy_pool_counts().is_empty(), "{label}: direct path must not allocate CopyRing");
    assert_eq!(imp.submit_count(), 0, "{label}: direct path with no pending fence must not submit");
    assert_eq!(direct_out, copy_out, "{label}: direct vs copy readback mismatch");
    // Still active: must not be released yet even though GPU sampling completed.
    assert_eq!(direct_released.load(Ordering::SeqCst), 0, "{label}: released while active");

    // Retire via clear + prepare: must release exactly once.
    direct_surface.clear();
    direct_renderer.prepare(device, queue, &[], size);
    device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    assert_eq!(direct_released.load(Ordering::SeqCst), 1, "{label}: released once after retire");
}

#[test]
fn direct_sample_matches_copy_for_bgra_rgba16f_nv12_and_p010() {
    let Some((device, queue)) = super::super::importer_tests::headless_wgpu_with_16bit_norm()
    else {
        return;
    };
    let (w, h) = (8u32, 8u32);

    // 1. BGRA8 (no-fence legal input, via GpuFrame / push_gpu_frame).
    let bgra = try_make_shared_d3d12(&device, w, h, 1, DXGI_FORMAT_B8G8R8A8_UNORM).expect("BGRA8");
    let mut bgra_bytes = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            bgra_bytes.extend_from_slice(&[
                (x * 31 + 10) as u8,
                (y * 29 + 20) as u8,
                ((x + y) * 17 + 5) as u8,
                255,
            ]);
        }
    }
    upload_plane_to_common(&device, &queue,
        &bgra,
        w,
        h,
        0,
        rune_gpu::TextureFormat::Bgra8Unorm,
        w * 4,
        &bgra_bytes,
    );
    render_pair_and_assert_parity(
        &device,
        &queue,
        (w, h),
        rune_gpu::TextureFormat::Rgba8Unorm,
        1.0,
        |direct| {
            SharedTexture::from_d3d12_resource(&bgra, 0)
                .unwrap()
                .direct_sample(direct)
        },
        true,
        "BGRA8",
    );

    // 2. RGBA16F (linear HDR values > 1.0, including 0.25, 1.5, 2.0, 1.0 in IEEE-754 binary16).
    let rgba16 =
        try_make_shared_d3d12(&device, w, h, 1, DXGI_FORMAT_R16G16B16A16_FLOAT).expect("RGBA16F");
    let mut f16_bytes = Vec::with_capacity((w * h * 8) as usize);
    let sample_f16: [u16; 4] = [0x3400, 0x3E00, 0x4000, 0x3C00]; // 0.25, 1.5, 2.0, 1.0
    for y in 0..h {
        for x in 0..w {
            let r = if (x + y) % 2 == 0 { sample_f16[0] } else { sample_f16[2] };
            for ch in [r, sample_f16[1], sample_f16[2], sample_f16[3]] {
                f16_bytes.extend_from_slice(&ch.to_le_bytes());
            }
        }
    }
    upload_plane_to_common(&device, &queue,
        &rgba16,
        w,
        h,
        0,
        rune_gpu::TextureFormat::Rgba16Float,
        w * 8,
        &f16_bytes,
    );
    render_pair_and_assert_parity(
        &device,
        &queue,
        (w, h),
        rune_gpu::TextureFormat::Rgba16Float,
        4.0,
        |direct| {
            SharedTexture::from_d3d12_resource(&rgba16, 0)
                .unwrap()
                .with_hdr_peak_nits(1000.0)
                .direct_sample(direct)
        },
        false,
        "RGBA16F",
    );

    // 3. NV12 with non-neutral chroma (catches swapped/missing UV plane), limited + full, 709 + 2020.
    if let Some(nv12) = try_make_shared_d3d12(&device, w, h, 1, DXGI_FORMAT_NV12) {
        let mut y_bytes = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                y_bytes.push((40 + x * 18 + y * 8) as u8);
            }
        }
        let mut uv_bytes = Vec::with_capacity((w * h / 2) as usize);
        for y in 0..(h / 2) {
            for x in 0..(w / 2) {
                let (u, v) = if (x + y) % 2 == 0 { (60u8, 210u8) } else { (205u8, 55u8) };
                uv_bytes.extend_from_slice(&[u, v]);
            }
        }
        upload_plane_to_common(&device, &queue,
            &nv12,
            w,
            h,
            0,
            rune_gpu::TextureFormat::R8Unorm,
            w,
            &y_bytes,
        );
        upload_plane_to_common(&device, &queue,
            &nv12,
            w / 2,
            h / 2,
            1,
            rune_gpu::TextureFormat::Rg8Unorm,
            w,
            &uv_bytes,
        );
        for (full, matrix, gamut, label) in [
            (false, Matrix::Bt709, ColorGamut::Srgb, "NV12-video-709"),
            (true, Matrix::Bt709, ColorGamut::Srgb, "NV12-full-709"),
            (false, Matrix::Bt2020, ColorGamut::Bt2020, "NV12-video-2020"),
        ] {
            let color = ColorInfo { matrix, transfer: Transfer::Bt709, gamut };
            render_pair_and_assert_parity(
                &device,
                &queue,
                (w, h),
                rune_gpu::TextureFormat::Rgba8Unorm,
                1.0,
                |direct| {
                    SharedTexture::from_d3d12_resource(&nv12, 0)
                        .unwrap()
                        .with_full_range(full)
                        .with_color(color)
                        .direct_sample(direct)
                },
                false,
                label,
            );
        }
    }

    // 4. P010 (high-10-bit left-aligned `<< 6`), limited + full, BT.709 + BT.2020/PQ with peak nits.
    if let Some(p010) = try_make_shared_d3d12(&device, w, h, 1, DXGI_FORMAT_P010) {
        let mut y_bytes = Vec::with_capacity((w * h * 2) as usize);
        for y in 0..h {
            for x in 0..w {
                let v10 = (100 + x * 90 + y * 20).min(1023) as u16;
                y_bytes.extend_from_slice(&(v10 << 6).to_le_bytes());
            }
        }
        let mut uv_bytes = Vec::with_capacity((w * h) as usize);
        for y in 0..(h / 2) {
            for x in 0..(w / 2) {
                let (u10, v10) = if (x + y) % 2 == 0 { (240u16, 820u16) } else { (800u16, 220u16) };
                uv_bytes.extend_from_slice(&(u10 << 6).to_le_bytes());
                uv_bytes.extend_from_slice(&(v10 << 6).to_le_bytes());
            }
        }
        upload_plane_to_common(&device, &queue,
            &p010,
            w,
            h,
            0,
            rune_gpu::TextureFormat::R16Unorm,
            w * 2,
            &y_bytes,
        );
        upload_plane_to_common(&device, &queue,
            &p010,
            w / 2,
            h / 2,
            1,
            rune_gpu::TextureFormat::Rg16Unorm,
            w * 2,
            &uv_bytes,
        );
        for (full, color, label) in [
            (
                false,
                ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Bt709, gamut: ColorGamut::Srgb },
                "P010-video-709",
            ),
            (
                true,
                ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Bt709, gamut: ColorGamut::Srgb },
                "P010-full-709",
            ),
            (
                false,
                ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Pq, gamut: ColorGamut::Bt2020 },
                "P010-video-2020-PQ",
            ),
        ] {
            render_pair_and_assert_parity(
                &device,
                &queue,
                (w, h),
                rune_gpu::TextureFormat::Rgba8Unorm,
                1.0,
                |direct| {
                    SharedTexture::from_d3d12_resource(&p010, 0)
                        .unwrap()
                        .with_full_range(full)
                        .with_color(color)
                        .with_hdr_peak_nits(1000.0)
                        .direct_sample(direct)
                },
                false,
                label,
            );
        }
    }
}

#[test]
fn d3d11_producer_shared_fence_direct_sample_and_bind_fallbacks() {
    let Some(gpu) = Gpu::headless_wgpu() else {
        return;
    };
    let Some((_, luid)) = rune_gpu::d3d11_interop::d3d12_device_luid(&gpu.device) else {
        return;
    };
    let Ok(d3d11) = rune_gpu::d3d11_interop::create_d3d11_device_for_luid(luid, false, true) else {
        return;
    };
    let Ok(dev5): Result<ID3D11Device5, _> = d3d11.device.cast() else {
        return;
    };
    let Ok(ctx4): Result<ID3D11DeviceContext4, _> = d3d11.context.cast() else {
        return;
    };

    let (w, h) = (8u32, 8u32);
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: (D3D11_RESOURCE_MISC_SHARED.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0) as u32,
    };
    let mut tex: Option<ID3D11Texture2D> = None;
    // SAFETY: valid descriptor and out-pointer on live D3D11 device.
    unsafe { d3d11.device.CreateTexture2D(&desc, None, Some(&mut tex)) }.expect("D3D11 tex");
    let tex = tex.expect("D3D11 tex object");

    let mut pixels = vec![0u8; (w * h * 4) as usize];
    for px in pixels.chunks_exact_mut(4) {
        px.copy_from_slice(&[30, 140, 220, 255]); // BGRA
    }
    let mut d3d11_fence: Option<ID3D11Fence> = None;
    // SAFETY: valid fence creation on live ID3D11Device5.
    unsafe { dev5.CreateFence(0, D3D11_FENCE_FLAG_SHARED, &mut d3d11_fence) }.expect("D3D11 fence");
    let d3d11_fence = d3d11_fence.expect("D3D11 fence object");
    // SAFETY: creates a uniquely owned NT handle for the shared D3D11 fence.
    let raw_fh = unsafe { d3d11_fence.CreateSharedHandle(None, GENERIC_ALL, None) }
        .expect("share D3D11 fence");
    // SAFETY: `raw_fh` is a uniquely owned valid Win32 handle.
    let fence_handle = unsafe { OwnedHandle::from_raw_handle(raw_fh) };
    // SAFETY: `tex` is a live `w x h` BGRA8 texture; `pixels` holds `w * h * 4` bytes.
    unsafe {
        ctx4.UpdateSubresource(&tex, 0, None, pixels.as_ptr().cast(), w * 4, 0);
        ctx4.Signal(&d3d11_fence, 1).expect("D3D11 Signal");
        ctx4.Flush();
    }

    let rel_fence = make_named_fence(&gpu.device, "d3d11-rel");
    let released = Arc::new(AtomicUsize::new(0));
    let r = released.clone();
    let acq = ProducerFence::from_d3d12_handle(fence_handle, 1).unwrap();
    let frame = SharedTexture::from_d3d11_texture(&tex, 0)
        .unwrap()
        .direct_sample(true)
        .with_producer_fence(acq)
        .release_fence(&rel_fence.name, 1)
        .on_release(move || { r.fetch_add(1, Ordering::SeqCst); });
    assert!(frame.wants_direct_sample());

    let mut renderer = SurfaceRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba8Unorm);
    let surface = NativeSurface::new();
    surface.push_shared(frame, 1).unwrap();
    let direct_out = render_into_on(
        &gpu.device,
        &gpu.queue,
        &mut renderer,
        &[draw(&surface, [0.0, 0.0, w as f32, h as f32])],
        (w, h),
        rune_gpu::TextureFormat::Rgba8Unorm,
    );
    let imp = renderer.windows_importer().unwrap();
    assert_eq!(imp.copies_encoded_count(), 0);
    assert!(imp.copy_pool_counts().is_empty());
    assert_eq!(released.load(Ordering::SeqCst), 0);
    assert_eq!(rel_fence.completed(), 0);
    // Expected RGBA from BGRA [30, 140, 220, 255].
    assert_eq!(&direct_out[0..4], &[220, 140, 30, 255]);

    surface.clear();
    renderer.prepare(&gpu.device, &gpu.queue, &[], (w, h));
    rel_fence.wait_for(&gpu.device, 1, "d3d11 direct release fence");
    assert_eq!(released.load(Ordering::SeqCst), 1);

    // D3D11 RT-only (no D3D11_BIND_SHADER_RESOURCE) must fail closed to copy fallback.
    let rt_only_desc = D3D11_TEXTURE2D_DESC {
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        ..desc
    };
    let mut rt_only: Option<ID3D11Texture2D> = None;
    // SAFETY: valid descriptor and out-pointer on live D3D11 device.
    if unsafe { d3d11.device.CreateTexture2D(&rt_only_desc, None, Some(&mut rt_only)) }.is_ok()
        && let Some(rt_only) = rt_only
    {
        let rt_rel = Arc::new(AtomicUsize::new(0));
        let rr = rt_rel.clone();
        let f = SharedTexture::from_d3d11_texture(&rt_only, 0)
            .unwrap()
            .direct_sample(true)
            .on_release(move || { rr.fetch_add(1, Ordering::SeqCst); });
        assert!(!f.wants_direct_sample());
        surface.push_shared(f, 2).unwrap();
        let _ = render_into_on(&gpu.device, &gpu.queue,
            &mut renderer,
            &[draw(&surface, [0.0, 0.0, w as f32, h as f32])],
            (w, h),
            rune_gpu::TextureFormat::Rgba8Unorm,
        );
        assert_eq!(surface.last_import_path(), Some(SurfaceImportPath::Copy));
        assert_eq!(renderer.windows_importer().unwrap().copies_encoded_count(), 1);
        assert_eq!(rt_rel.load(Ordering::SeqCst), 1);
    }

    // D3D11 keyed-mutex texture must also fail closed (`wants_direct_sample() == false`).
    let km_desc = D3D11_TEXTURE2D_DESC {
        MiscFlags: (D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0)
            as u32,
        ..desc
    };
    let mut km_tex: Option<ID3D11Texture2D> = None;
    // SAFETY: valid descriptor and out-pointer on live D3D11 device.
    if unsafe { d3d11.device.CreateTexture2D(&km_desc, None, Some(&mut km_tex)) }.is_ok()
        && let Some(km_tex) = km_tex
    {
        let f = SharedTexture::from_d3d11_texture(&km_tex, 0)
            .unwrap()
            .direct_sample(true);
        assert!(!f.wants_direct_sample());
    }
}

#[test]
fn direct_sample_ring_reuse_repaint_and_retirement_paths() {
    let Some(gpu) = Gpu::headless_wgpu() else {
        return;
    };
    let (w, h) = (8u32, 8u32);
    let rect = [0.0, 0.0, w as f32, h as f32];

    for ring_len in [2usize, 3usize] {
        let ring: Vec<NamedTex> = (0..ring_len)
            .map(|i| {
                make_named_tex(
                    &gpu.device,
                    &format!("ring{ring_len}-{i}"),
                    w,
                    h,
                    1,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                )
            })
            .collect();
        let rel_fence = make_named_fence(&gpu.device, &format!("ring{ring_len}-rel"));
        let mut renderer = SurfaceRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba8Unorm);
        let surface = NativeSurface::new();
        let total = 9usize;
        let counts: Vec<Arc<AtomicUsize>> = (0..total).map(|_| Arc::new(AtomicUsize::new(0))).collect();

        for i in 0..total {
            let slot = &ring[i % ring_len];
            let seq = (i + 1) as u64;
            let c = counts[i].clone();
            let frame = SharedTexture::named(&slot.name, w, h)
                .direct_sample(true)
                .release_fence(&rel_fence.name, seq)
                .on_release(move || { c.fetch_add(1, Ordering::SeqCst); });
            surface.push_shared(frame, seq).unwrap();
            let _ = render_into_on(&gpu.device, &gpu.queue,
                &mut renderer,
                &[draw(&surface, rect)],
                (w, h),
                rune_gpu::TextureFormat::Rgba8Unorm,
            );
            // Repaint active frame without pushing a new one: must remain retained.
            if i == 0 {
                for _ in 0..2 {
                    let _ = render_into_on(&gpu.device, &gpu.queue,
                        &mut renderer,
                        &[draw(&surface, rect)],
                        (w, h),
                        rune_gpu::TextureFormat::Rgba8Unorm,
                    );
                }
            }
            for (prev, cnt) in counts[..i].iter().enumerate() {
                assert_eq!(cnt.load(Ordering::SeqCst), 1, "ring={ring_len} prev={prev} at i={i}");
            }
            assert_eq!(counts[i].load(Ordering::SeqCst), 0, "ring={ring_len} active i={i}");
            assert_eq!(rel_fence.completed(), i as u64, "ring={ring_len} fence at i={i}");
        }

        let imp = renderer.windows_importer().unwrap();
        assert_eq!(imp.copies_encoded_count(), 0);
        assert!(imp.copy_pool_counts().is_empty());
        assert_eq!(imp.source_wrap_count(), ring_len, "ring handles must hit cache");

        // Superseded (never-drawn) frame fires immediately once.
        let skipped = Arc::new(AtomicUsize::new(0));
        let sk = skipped.clone();
        surface
            .push_shared(
                SharedTexture::named(&ring[0].name, w, h)
                    .direct_sample(true)
                    .on_release(move || { sk.fetch_add(1, Ordering::SeqCst); }),
                100,
            )
            .unwrap();
        let final_rel = Arc::new(AtomicUsize::new(0));
        let fr = final_rel.clone();
        surface
            .push_shared(
                SharedTexture::named(&ring[1].name, w, h)
                    .direct_sample(true)
                    .release_fence(&rel_fence.name, 101)
                    .on_release(move || { fr.fetch_add(1, Ordering::SeqCst); }),
                101,
            )
            .unwrap();
        assert_eq!(skipped.load(Ordering::SeqCst), 1);

        let _ = render_into_on(&gpu.device, &gpu.queue,
            &mut renderer,
            &[draw(&surface, rect)],
            (w, h),
            rune_gpu::TextureFormat::Rgba8Unorm,
        );
        assert_eq!(counts[total - 1].load(Ordering::SeqCst), 1);
        assert_eq!(rel_fence.completed(), total as u64);
        assert_eq!(final_rel.load(Ordering::SeqCst), 0);

        // Dropping surface + renderer releases the final active frame and signals its fence.
        drop(surface);
        drop(renderer);
        gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
        assert_eq!(final_rel.load(Ordering::SeqCst), 1);
        assert_eq!(rel_fence.completed(), 101);
    }

    // Cloned unnamed NT-handle templates hit the cache with independent per-frame releases.
    let t0 = make_named_tex(&gpu.device, "nt0", w, h, 1, DXGI_FORMAT_B8G8R8A8_UNORM);
    let t1 = make_named_tex(&gpu.device, "nt1", w, h, 1, DXGI_FORMAT_B8G8R8A8_UNORM);
    let tmpl = [
        SharedTexture::from_d3d12_resource(&t0.resource, 0).unwrap().direct_sample(true),
        SharedTexture::from_d3d12_resource(&t1.resource, 0).unwrap().direct_sample(true),
    ];
    let mut renderer = SurfaceRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba8Unorm);
    let surface = NativeSurface::new();
    let released = Arc::new(AtomicUsize::new(0));
    for seq in 1..=4u64 {
        let r = released.clone();
        let f = tmpl[(seq as usize - 1) % 2].clone().on_release(move || { r.fetch_add(1, Ordering::SeqCst); });
        surface.push_shared(f, seq).unwrap();
        let _ = render_into_on(&gpu.device, &gpu.queue,
            &mut renderer,
            &[draw(&surface, rect)],
            (w, h),
            rune_gpu::TextureFormat::Rgba8Unorm,
        );
        assert_eq!(released.load(Ordering::SeqCst), seq as usize - 1);
    }
    assert_eq!(renderer.windows_importer().unwrap().source_wrap_count(), 2);
    assert_eq!(renderer.windows_importer().unwrap().copies_encoded_count(), 0);
    surface.clear();
    renderer.prepare(&gpu.device, &gpu.queue, &[], (w, h));
    assert_eq!(released.load(Ordering::SeqCst), 4);
}

#[test]
fn direct_sample_fallback_matrix_cache_keying_and_monotonic_fence() {
    let Some(gpu) = Gpu::headless_wgpu() else {
        return;
    };
    let (w, h) = (8u32, 8u32);
    let rect = [0.0, 0.0, w as f32, h as f32];

    // 1. Multi-slice array falls back to CopyRing (even for slice 0) and reuses one copy entry.
    let arr = make_named_tex(&gpu.device, "arr", w, h, 2, DXGI_FORMAT_B8G8R8A8_UNORM);
    let mut renderer = SurfaceRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba8Unorm);
    let surface = NativeSurface::new();
    for slice in [0u32, 1u32] {
        let rel = Arc::new(AtomicUsize::new(0));
        let r = rel.clone();
        surface
            .push_shared(
                SharedTexture::named(&arr.name, w, h)
                    .array_slice(slice)
                    .direct_sample(true)
                    .on_release(move || { r.fetch_add(1, Ordering::SeqCst); }),
                u64::from(slice + 1),
            )
            .unwrap();
        let _ = render_into_on(&gpu.device, &gpu.queue,
            &mut renderer,
            &[draw(&surface, rect)],
            (w, h),
            rune_gpu::TextureFormat::Rgba8Unorm,
        );
        assert_eq!(surface.last_import_path(), Some(SurfaceImportPath::Copy));
        assert_eq!(rel.load(Ordering::SeqCst), 1, "array slice {slice} releases after copy");
    }
    let imp = renderer.windows_importer().unwrap();
    assert_eq!(imp.copies_encoded_count(), 2);
    assert_eq!(imp.source_wrap_count(), 1);

    // 2. AYUV stays on copy fallback when requested with direct_sample(true).
    if gpu.device.features().contains(rune_gpu::Features::TEXTURE_FORMAT_AYUV)
        && let Some(ayuv) = try_make_shared_d3d12(&gpu.device, w, h, 1, DXGI_FORMAT_AYUV)
    {
        let mut ayuv_renderer =
            SurfaceRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba8Unorm);
        let ayuv_surface = NativeSurface::new();
        let rel = Arc::new(AtomicUsize::new(0));
        let r = rel.clone();
        let f = SharedTexture::from_d3d12_resource(&ayuv, 0)
            .unwrap()
            .direct_sample(true)
            .on_release(move || { r.fetch_add(1, Ordering::SeqCst); });
        assert_eq!(f.format(), Format::AyuvVideo);
        ayuv_surface.push_shared(f, 1).unwrap();
        let _ = render_into_on(&gpu.device, &gpu.queue,
            &mut ayuv_renderer,
            &[draw(&ayuv_surface, rect)],
            (w, h),
            rune_gpu::TextureFormat::Rgba8Unorm,
        );
        assert_eq!(ayuv_surface.last_import_path(), Some(SurfaceImportPath::Copy));
        assert_eq!(ayuv_renderer.windows_importer().unwrap().copies_encoded_count(), 1);
        assert_eq!(rel.load(Ordering::SeqCst), 1);
    }

    // 3. Same named handle with direct_sample(true) then direct_sample(false) uses two distinct
    //    cache entries and keeps release_fence monotonic.
    let single = make_named_tex(&gpu.device, "both", w, h, 1, DXGI_FORMAT_B8G8R8A8_UNORM);
    let fence = make_named_fence(&gpu.device, "both-rel");
    let mut both_renderer = SurfaceRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba8Unorm);
    let both_surface = NativeSurface::new();
    let r1 = Arc::new(AtomicUsize::new(0));
    let r2 = Arc::new(AtomicUsize::new(0));
    let (r1c, r2c) = (r1.clone(), r2.clone());
    both_surface
        .push_shared(
            SharedTexture::named(&single.name, w, h)
                .direct_sample(true)
                .release_fence(&fence.name, 1)
                .on_release(move || { r1c.fetch_add(1, Ordering::SeqCst); }),
            1,
        )
        .unwrap();
    let _ = render_into_on(&gpu.device, &gpu.queue,
        &mut both_renderer,
        &[draw(&both_surface, rect)],
        (w, h),
        rune_gpu::TextureFormat::Rgba8Unorm,
    );
    assert_eq!(both_surface.last_import_path(), Some(SurfaceImportPath::Direct));
    assert_eq!(both_renderer.windows_importer().unwrap().cached_texture_count(), 1);
    assert_eq!(both_renderer.windows_importer().unwrap().copies_encoded_count(), 0);
    assert_eq!(r1.load(Ordering::SeqCst), 0);

    both_surface
        .push_shared(
            SharedTexture::named(&single.name, w, h)
                .direct_sample(false)
                .release_fence(&fence.name, 2)
                .on_release(move || { r2c.fetch_add(1, Ordering::SeqCst); }),
            2,
        )
        .unwrap();
    let _ = render_into_on(&gpu.device, &gpu.queue,
        &mut both_renderer,
        &[draw(&both_surface, rect)],
        (w, h),
        rune_gpu::TextureFormat::Rgba8Unorm,
    );
    fence.wait_for(&gpu.device, 2, "direct->copy monotonic fence");
    assert_eq!(both_surface.last_import_path(), Some(SurfaceImportPath::Copy));
    assert_eq!(both_renderer.windows_importer().unwrap().cached_texture_count(), 2);
    assert_eq!(both_renderer.windows_importer().unwrap().copies_encoded_count(), 1);
    assert_eq!(r1.load(Ordering::SeqCst), 1);
    assert_eq!(r2.load(Ordering::SeqCst), 1);
    assert_eq!(fence.completed(), 2);

    // 4. Missing named handle fails import and fires on_release immediately once.
    let missing_rel = Arc::new(AtomicUsize::new(0));
    let mr = missing_rel.clone();
    let missing_name = unique_name("does-not-exist");
    both_surface
        .push_shared(
            SharedTexture::named(&missing_name, w, h)
                .direct_sample(true)
                .on_release(move || { mr.fetch_add(1, Ordering::SeqCst); }),
            3,
        )
        .unwrap();
    both_renderer.prepare(&gpu.device, &gpu.queue, &[draw(&both_surface, rect)], (w, h));
    assert!(both_surface.last_error().is_some());
    assert_eq!(missing_rel.load(Ordering::SeqCst), 1);
}

#[test]
fn direct_sample_standalone_surface_importer_tracks_submit() {
    let Some(gpu) = Gpu::headless_wgpu() else {
        return;
    };
    let tex = make_named_tex(&gpu.device, "standalone", 8, 8, 1, DXGI_FORMAT_B8G8R8A8_UNORM);
    let fence = make_named_fence(&gpu.device, "standalone-rel");
    let released = Arc::new(AtomicUsize::new(0));
    let r = released.clone();
    let surface = NativeSurface::new();
    surface
        .push_shared(
            SharedTexture::named(&tex.name, 8, 8)
                .direct_sample(true)
                .release_fence(&fence.name, 1)
                .on_release(move || { r.fetch_add(1, Ordering::SeqCst); }),
            1,
        )
        .unwrap();

    let mut importer = SurfaceImporter::new(&gpu.device);
    let imported = importer.import(&gpu.queue, &surface).unwrap().expect("imported");
    assert_eq!(surface.last_import_path(), Some(SurfaceImportPath::Direct));
    assert!(importer.has_pending_submit(), "direct-sampled frame must be submit-tracked");
    assert_eq!(importer.windows_importer().unwrap().copies_encoded_count(), 0);
    drop(imported);

    let enc = gpu.device.create_command_encoder(&Default::default());
    importer.submit(&gpu.queue, enc);
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    assert_eq!(released.load(Ordering::SeqCst), 0, "still cached and in surface");

    surface.clear();
    importer.clear();
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    assert_eq!(surface.last_import_path(), None);
    assert_eq!(released.load(Ordering::SeqCst), 1);
    assert_eq!(fence.completed(), 1);
}

#[test]
fn direct_sample_reports_import_path_for_direct_and_fallback() {
    let Some(gpu) = Gpu::headless_wgpu() else {
        return;
    };
    let single = make_named_tex(&gpu.device, "path-direct", 8, 8, 1, DXGI_FORMAT_B8G8R8A8_UNORM);
    let array = make_named_tex(&gpu.device, "path-array", 8, 8, 2, DXGI_FORMAT_B8G8R8A8_UNORM);
    let mut importer = SurfaceImporter::new(&gpu.device);
    let surface = NativeSurface::new();
    assert_eq!(surface.last_import_path(), None);

    surface
        .push_shared(SharedTexture::named(&single.name, 8, 8).direct_sample(true), 1)
        .unwrap();
    let _ = importer.import(&gpu.queue, &surface).unwrap().expect("direct imported");
    assert_eq!(surface.last_import_path(), Some(SurfaceImportPath::Direct));

    surface
        .push_shared(SharedTexture::named(&array.name, 8, 8).direct_sample(true), 2)
        .unwrap();
    let _ = importer.import(&gpu.queue, &surface).unwrap().expect("fallback imported");
    assert_eq!(surface.last_import_path(), Some(SurfaceImportPath::Copy));

    surface.clear();
    importer.clear();
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    assert_eq!(surface.last_import_path(), None);
}
