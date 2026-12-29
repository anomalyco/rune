//! Windows D3D12 tests for [`super::D3d12Frame`] and `NativeSurface::push_d3d12_frame*`.

#![allow(unsafe_code)]

use super::{
    CropRect, D3d12Frame, DxWrapper, ID3D12Device, ID3D12Fence, ID3D12Resource, device_generation,
    presenting_device, wait_presenting_device,
};
use std::time::Duration;

#[cfg(feature = "dx12-backend")]
use crate::native_surface::gpu_tests::{Gpu, draw, pixel};
#[cfg(feature = "dx12-backend")]
use crate::native_surface::transfer_tests::render_into;
#[cfg(feature = "dx12-backend")]
use crate::native_surface::{
    ColorGamut, ColorInfo, DEFAULT_HDR_PEAK_NITS, Format, Matrix, NativeSurface, Orient,
    SurfaceRenderer, Transfer, p010_reference,
};
#[cfg(feature = "dx12-backend")]
use rune_gpu::win_com::{
    CreateDXGIFactory1, D3D_FEATURE_LEVEL_11_0, D3D12_FENCE_FLAG_NONE, D3D12_HEAP_FLAG_NONE,
    D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC,
    D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
    D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON, D3D12_TEXTURE_LAYOUT_UNKNOWN,
    D3D12CreateDevice, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_FORMAT_P010,
    DXGI_SAMPLE_DESC, IDXGIAdapter, IDXGIFactory4,
};
#[cfg(feature = "dx12-backend")]
use std::sync::Arc;
#[cfg(feature = "dx12-backend")]
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn d3d12_frame_public_exports_and_null_raw_rejected() {
    let _get: fn() -> Option<ID3D12Device> = presenting_device;
    let _wait: fn(Duration) -> Option<ID3D12Device> = wait_presenting_device;
    let _gen: fn() -> u64 = device_generation;
    let _new: fn(ID3D12Resource) -> Result<D3d12Frame, String> = D3d12Frame::new;
    let _fence: fn(D3d12Frame, ID3D12Fence, u64) -> Result<D3d12Frame, String> =
        D3d12Frame::with_ready_fence;
    let _crop: fn(D3d12Frame, CropRect) -> Result<D3d12Frame, String> = D3d12Frame::with_crop;
    let _as_raw: fn(&ID3D12Device) -> *mut core::ffi::c_void = DxWrapper::as_raw;

    // SAFETY: null pointer is explicitly handled and rejected without dereferencing.
    let err = unsafe { D3d12Frame::from_raw_resource(core::ptr::null_mut()) }.unwrap_err();
    assert!(err.contains("null"), "unexpected error: {err}");
}

#[cfg(feature = "dx12-backend")]
fn try_make_private_d3d12_tex(
    raw: &ID3D12Device,
    width: u32,
    height: u32,
    array_size: u16,
    dxgi_format: DXGI_FORMAT,
) -> Option<ID3D12Resource> {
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
        // SAFETY: valid descriptors and out-pointer on a live `ID3D12Device`; intentionally uses
        // `D3D12_HEAP_FLAG_NONE` (non-shared) to mirror external D3D12VA decoder pools.
        if unsafe {
            raw.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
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

#[cfg(feature = "dx12-backend")]
fn srgb_u8(x: f32) -> u8 {
    let x = if x <= 0.0031308 { x * 12.92 } else { 1.055 * x.powf(1.0 / 2.4) - 0.055 };
    (x.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[cfg(feature = "dx12-backend")]
fn upload_biplanar(
    gpu: &Gpu,
    resource: &ID3D12Resource,
    w: u32,
    h: u32,
    formats: [rune_gpu::TextureFormat; 2],
    bytes_per_row: u32,
    y_bytes: &[u8],
    uv_bytes: &[u8],
) {
    let p0_desc = rune_gpu::TextureDescriptor {
        label: Some("d3d12_frame_y"),
        size: rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: formats[0],
        usage: rune_gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    };
    let p1_desc = rune_gpu::TextureDescriptor {
        label: Some("d3d12_frame_uv"),
        size: rune_gpu::Extent3d { width: w / 2, height: h / 2, depth_or_array_layers: 1 },
        format: formats[1],
        ..p0_desc
    };
    let p0 = gpu.device.texture_from_d3d12_plane(
        resource.clone(),
        &p0_desc,
        D3D12_RESOURCE_STATE_COMMON,
        0,
    );
    let p1 = gpu.device.texture_from_d3d12_plane(
        resource.clone(),
        &p1_desc,
        D3D12_RESOURCE_STATE_COMMON,
        1,
    );
    gpu.queue.write_texture(
        p0.as_image_copy(),
        y_bytes,
        rune_gpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(bytes_per_row),
            rows_per_image: None,
        },
        p0_desc.size,
    );
    gpu.queue.write_texture(
        p1.as_image_copy(),
        uv_bytes,
        rune_gpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(bytes_per_row),
            rows_per_image: None,
        },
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
}

#[cfg(feature = "dx12-backend")]
#[test]
fn d3d12_frame_validation_metadata_and_release_lifecycle() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    let Some(raw) = gpu.device.try_raw_d3d12_device() else { return };

    if let Some(bgra) = try_make_private_d3d12_tex(raw, 16, 16, 1, DXGI_FORMAT_B8G8R8A8_UNORM) {
        let err = D3d12Frame::new(bgra).unwrap_err();
        assert!(err.contains("NV12 or P010"), "unexpected error: {err}");
    }
    if let Some(arr) = try_make_private_d3d12_tex(raw, 16, 16, 2, DXGI_FORMAT_NV12) {
        let err = D3d12Frame::new(arr).unwrap_err();
        assert!(err.contains("single-slice"), "unexpected error: {err}");
    }

    let Some(nv12) = try_make_private_d3d12_tex(raw, 16, 16, 1, DXGI_FORMAT_NV12) else {
        return;
    };
    // SAFETY: plain non-shared fence on the live D3D12 device.
    let fence: ID3D12Fence = unsafe { raw.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();

    // Crop validation and full-rect normalization.
    assert!(D3d12Frame::new(nv12.clone()).unwrap().with_crop(CropRect::new(0, 0, 0, 8)).is_err());
    assert!(D3d12Frame::new(nv12.clone()).unwrap().with_crop(CropRect::new(4, 0, 16, 8)).is_err());
    assert!(
        D3d12Frame::new(nv12.clone())
            .unwrap()
            .with_crop(CropRect::new(u32::MAX, 0, 2, 2))
            .is_err()
    );
    let full = D3d12Frame::new(nv12.clone())
        .unwrap()
        .with_crop(CropRect::new(0, 0, 16, 8))
        .unwrap()
        .with_crop(CropRect::full([16, 16]))
        .unwrap();
    assert_eq!(full.crop(), None);
    assert_eq!(full.display_size(), [16, 16]);

    // Ready fence validation (null raw pointer and u64::MAX sentinel).
    let err = unsafe {
        // SAFETY: null pointer is explicitly rejected without dereferencing.
        D3d12Frame::new(nv12.clone())
            .unwrap()
            .with_raw_ready_fence(core::ptr::null_mut(), 1)
    }
    .unwrap_err();
    assert!(err.contains("null"), "unexpected error: {err}");
    let err = D3d12Frame::new(nv12.clone())
        .unwrap()
        .with_ready_fence(fence.clone(), u64::MAX)
        .unwrap_err();
    assert!(err.contains("u64::MAX"), "unexpected error: {err}");

    // Metadata builders and chained `on_release` disarming.
    let first = Arc::new(AtomicUsize::new(0));
    let second = Arc::new(AtomicUsize::new(0));
    let color = ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Bt709, gamut: ColorGamut::Srgb };
    let frame = D3d12Frame::new(nv12.clone())
        .unwrap()
        .with_full_range(true)
        .with_color(color)
        .with_hdr_peak_nits(f32::NAN)
        .with_crop(CropRect::new(0, 0, 16, 10))
        .unwrap()
        .with_ready_fence(fence, 3)
        .unwrap()
        .on_release({
            let first = first.clone();
            move || {
                first.fetch_add(1, Ordering::SeqCst);
            }
        })
        .on_release({
            let second = second.clone();
            move || {
                second.fetch_add(1, Ordering::SeqCst);
            }
        });
    assert_eq!(frame.size(), [16, 16]);
    assert_eq!(frame.display_size(), [16, 10]);
    assert_eq!(frame.format(), Format::Nv12Full);
    assert_eq!(frame.color(), color);
    assert_eq!(frame.hdr_peak_nits(), Some(DEFAULT_HDR_PEAK_NITS));
    assert!(frame.has_ready_fence());
    assert!(format!("{frame:?}").contains("D3d12Frame"));
    drop(frame);
    assert_eq!(first.load(Ordering::SeqCst), 0, "replaced on_release must be disarmed");
    assert_eq!(second.load(Ordering::SeqCst), 1, "active on_release must fire once on drop");

    // Invalid orientation rejects and fires `on_release` immediately.
    let surface = NativeSurface::new();
    let bad_orient_rel = Arc::new(AtomicUsize::new(0));
    let bad = D3d12Frame::new(nv12.clone()).unwrap().on_release({
        let r = bad_orient_rel.clone();
        move || {
            r.fetch_add(1, Ordering::SeqCst);
        }
    });
    assert!(surface.push_d3d12_frame_oriented(bad, 1, Orient([0, 0, 0, 0])).is_err());
    assert_eq!(bad_orient_rel.load(Ordering::SeqCst), 1);

    // Superseding an undrawn frame and clearing both fire `on_release` exactly once.
    let rel1 = Arc::new(AtomicUsize::new(0));
    let rel2 = Arc::new(AtomicUsize::new(0));
    surface
        .push_d3d12_frame(
            D3d12Frame::new(nv12.clone()).unwrap().on_release({
                let r = rel1.clone();
                move || {
                    r.fetch_add(1, Ordering::SeqCst);
                }
            }),
            2,
        )
        .unwrap();
    assert_eq!(rel1.load(Ordering::SeqCst), 0);
    surface
        .push_d3d12_frame(
            D3d12Frame::new(nv12).unwrap().on_release({
                let r = rel2.clone();
                move || {
                    r.fetch_add(1, Ordering::SeqCst);
                }
            }),
            3,
        )
        .unwrap();
    assert_eq!(rel1.load(Ordering::SeqCst), 1);
    assert_eq!(rel2.load(Ordering::SeqCst), 0);
    surface.clear();
    assert_eq!(rel2.load(Ordering::SeqCst), 1);
}

#[cfg(feature = "dx12-backend")]
#[test]
fn d3d12_frame_rejects_cross_device_ready_fence() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    let Some(raw) = gpu.device.try_raw_d3d12_device() else { return };
    let Some(nv12) = try_make_private_d3d12_tex(raw, 16, 16, 1, DXGI_FORMAT_NV12) else {
        return;
    };
    // SAFETY: standard DXGI factory + WARP adapter + D3D12 device creation for a distinct device.
    let warp_dev = unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory4>() else { return };
        let Ok(adapter) = factory.EnumWarpAdapter::<IDXGIAdapter>() else { return };
        let mut dev: Option<ID3D12Device> = None;
        if D3D12CreateDevice(Some(&adapter), D3D_FEATURE_LEVEL_11_0, &mut dev).is_err() {
            return;
        }
        let Some(dev) = dev else { return };
        dev
    };
    if warp_dev.as_raw() == raw.as_raw() {
        return;
    }
    // SAFETY: plain non-shared fence on the live WARP D3D12 device.
    let warp_fence: ID3D12Fence =
        unsafe { warp_dev.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
    let err = D3d12Frame::new(nv12)
        .unwrap()
        .with_ready_fence(warp_fence, 1)
        .unwrap_err();
    assert!(err.contains("different ID3D12Device"), "unexpected error: {err}");
}

#[cfg(feature = "dx12-backend")]
#[test]
fn d3d12_frame_non_shared_nv12_raw_fence_crop_and_retire_on_release() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    let Some(raw) = gpu.device.try_raw_d3d12_device() else { return };
    let (w, h) = (16u32, 16u32);
    let Some(resource) = try_make_private_d3d12_tex(raw, w, h, 1, DXGI_FORMAT_NV12) else {
        return;
    };
    // Top 8 rows bright (Y=235), bottom 8 padding rows dark (Y=16), neutral chroma.
    let mut y_bytes = vec![16u8; (w * h) as usize];
    y_bytes[..(w * 8) as usize].fill(235);
    let uv_bytes = vec![128u8; (w * h / 2) as usize];
    upload_biplanar(
        &gpu,
        &resource,
        w,
        h,
        [rune_gpu::TextureFormat::R8Unorm, rune_gpu::TextureFormat::Rg8Unorm],
        w,
        &y_bytes,
        &uv_bytes,
    );

    // SAFETY: plain non-shared fence on the live D3D12 device, initially unsignaled (0).
    let fence: ID3D12Fence = unsafe { raw.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
    let released = Arc::new(AtomicUsize::new(0));
    // SAFETY: `resource.as_raw()` and `fence.as_raw()` are live COM pointers owned by this test;
    // `from_raw_resource` / `with_raw_ready_fence` `AddRef` without consuming our references.
    let frame = unsafe {
        D3d12Frame::from_raw_resource(resource.as_raw())
            .unwrap()
            .with_raw_ready_fence(fence.as_raw(), 1)
            .unwrap()
    }
    .with_crop(CropRect::new(0, 0, w, 8))
    .unwrap()
    .on_release({
        let released = released.clone();
        move || {
            released.fetch_add(1, Ordering::SeqCst);
        }
    });

    let mut renderer = SurfaceRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba8Unorm);
    let surface = NativeSurface::new();
    surface.push_d3d12_frame(frame, 1).unwrap();

    // Signal the ready fence from a helper thread shortly after draw preparation begins so the
    // GPU-side `ID3D12CommandQueue::Wait` path is exercised without deadlocking.
    let signal_fence = fence.clone();
    let signaler = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        // SAFETY: `signal_fence` is a live free-threaded `ID3D12Fence`.
        unsafe { signal_fence.Signal(1) }.unwrap();
    });

    let out = render_into(
        &gpu,
        &mut renderer,
        &[draw(&surface, [0.0, 0.0, w as f32, 8.0])],
        (w, 8),
        rune_gpu::TextureFormat::Rgba8Unorm,
    );
    signaler.join().unwrap();
    assert_eq!(surface.last_error(), None);
    let bottom = pixel(&out, w, 8, 7);
    assert!(bottom[0] > 200, "expected bright cropped pixel, got {bottom:?}");
    // Still retained while displayed on `surface` and cached in `renderer`.
    assert_eq!(released.load(Ordering::SeqCst), 0);

    // Also push a frame with no fence and no callback (already complete on GPU).
    let plain = D3d12Frame::new(resource.clone()).unwrap();
    surface.push_d3d12_frame(plain, 2).unwrap();
    let _ = render_into(
        &gpu,
        &mut renderer,
        &[draw(&surface, [0.0, 0.0, w as f32, h as f32])],
        (w, h),
        rune_gpu::TextureFormat::Rgba8Unorm,
    );
    assert_eq!(surface.last_error(), None);

    surface.clear();
    drop(renderer);
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    assert_eq!(released.load(Ordering::SeqCst), 1);
    // Caller's original COM references remain valid after `D3d12Frame` drops.
    // SAFETY: plain query on a caller-owned live `ID3D12Resource`.
    assert_eq!(unsafe { resource.GetDesc() }.Height, h);
    // SAFETY: plain query on a caller-owned live `ID3D12Fence`.
    assert_eq!(unsafe { fence.GetCompletedValue() }, 1);
}

#[cfg(feature = "dx12-backend")]
#[test]
fn d3d12_frame_non_shared_p010_hdr_pq_renders_and_releases() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    let Some(raw) = gpu.device.try_raw_d3d12_device() else { return };
    if !crate::native_surface::pipeline::supports_16bit_unorm(&gpu.device) {
        return;
    }
    let (w, h) = (16u32, 16u32);
    let Some(resource) = try_make_private_d3d12_tex(raw, w, h, 1, DXGI_FORMAT_P010) else {
        return;
    };
    let y_val = 700u16 << 6;
    let c_val = 512u16 << 6;
    let y_bytes: Vec<u8> = std::iter::repeat_n(y_val, (w * h) as usize)
        .flat_map(u16::to_le_bytes)
        .collect();
    let uv_bytes: Vec<u8> = std::iter::repeat_n(c_val, (w * h / 2) as usize)
        .flat_map(u16::to_le_bytes)
        .collect();
    upload_biplanar(
        &gpu,
        &resource,
        w,
        h,
        [rune_gpu::TextureFormat::R16Unorm, rune_gpu::TextureFormat::Rg16Unorm],
        w * 2,
        &y_bytes,
        &uv_bytes,
    );

    // SAFETY: plain non-shared fence pre-signaled to 1 (exercises the already-completed fast path).
    let fence: ID3D12Fence = unsafe {
        let f: ID3D12Fence = raw.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        f.Signal(1).unwrap();
        f
    };
    let color =
        ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Pq, gamut: ColorGamut::Bt2020 };
    let released = Arc::new(AtomicUsize::new(0));
    let frame = D3d12Frame::new(resource)
        .unwrap()
        .with_color(color)
        .with_hdr_peak_nits(1000.0)
        .with_ready_fence(fence, 1)
        .unwrap()
        .on_release({
            let released = released.clone();
            move || {
                released.fetch_add(1, Ordering::SeqCst);
            }
        });

    let mut renderer = SurfaceRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba8Unorm);
    let surface = NativeSurface::new();
    surface.push_d3d12_frame(frame, 1).unwrap();
    let out = render_into(
        &gpu,
        &mut renderer,
        &[draw(&surface, [0.0, 0.0, w as f32, h as f32])],
        (w, h),
        rune_gpu::TextureFormat::Rgba8Unorm,
    );
    assert_eq!(surface.last_error(), None);
    let got = pixel(&out, w, 8, 8);
    let lin = p010_reference(y_val, c_val, c_val, Format::P010Video, color);
    let want = crate::native_surface::tone_map_bt2390(lin, 1000.0, 1.0).map(srgb_u8);
    for c in 0..3 {
        assert!(got[c].abs_diff(want[c]) <= 2, "P010 PQ ch={c}: got {got:?}, want {want:?}");
    }
    assert_eq!(released.load(Ordering::SeqCst), 0);
    surface.clear();
    drop(renderer);
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    assert_eq!(released.load(Ordering::SeqCst), 1);
}
