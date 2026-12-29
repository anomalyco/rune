//! Windows `NativeSurface::last_import_path` reporting and duplicated NT-handle cache-hit tests.

#![allow(unsafe_code)]

use super::*;
use crate::native_surface::gpu_tests::{Gpu, draw};
use crate::native_surface::transfer_tests::render_into_on;
use crate::native_surface::{
    Format, NativeSurface, SurfaceImportPath, SurfaceImporter, SurfaceRenderer,
};
use rune_gpu::win_com::{
    D3D11_BIND_RENDER_TARGET, D3D11_RESOURCE_MISC_SHARED, D3D11_RESOURCE_MISC_SHARED_NTHANDLE,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D12_HEAP_FLAG_SHARED, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS, D3D12_RESOURCE_FLAG_NONE,
    D3D12_RESOURCE_STATE_COMMON, D3D12_TEXTURE_LAYOUT_UNKNOWN, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_SAMPLE_DESC, IDXGIResource1,
};
use rune_win32::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle};
use rune_win32::Win32::System::Threading::GetCurrentProcess;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicUsize, Ordering};

struct SharedNtTex {
    _resource: ID3D12Resource,
    handle: OwnedHandle,
}

impl SharedNtTex {
    fn duplicate_handle(&self) -> OwnedHandle {
        let mut dup: HANDLE = std::ptr::null_mut();
        // SAFETY: duplicates this process's live owned NT handle into this process.
        let ok = unsafe {
            let proc = GetCurrentProcess();
            DuplicateHandle(
                proc,
                self.handle.as_raw_handle(),
                proc,
                &mut dup,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        assert_ne!(ok, 0, "DuplicateHandle must succeed for live NT shared handle");
        // SAFETY: `dup` is a freshly duplicated uniquely owned Win32 kernel handle.
        unsafe { OwnedHandle::from_raw_handle(dup) }
    }
}

fn make_shared_nt_tex(
    device: &rune_gpu::Device,
    width: u32,
    height: u32,
    array_size: u16,
) -> SharedNtTex {
    let raw = device.try_raw_d3d12_device().expect("DX12 backend");
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let mut resource = None;
    for flags in [
        D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
        D3D12_RESOURCE_FLAG_NONE,
    ] {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: u64::from(width),
            Height: height,
            DepthOrArraySize: array_size,
            MipLevels: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: flags,
        };
        let mut out: Option<ID3D12Resource> = None;
        // SAFETY: valid descriptors and out-pointer on a live D3D12 device.
        if unsafe {
            raw.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_SHARED,
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut out,
            )
        }
        .is_ok()
            && out.is_some()
        {
            resource = out;
            break;
        }
    }
    let resource = resource.expect("CreateCommittedResource shared");
    // SAFETY: creates an unnamed uniquely owned NT shared handle for `resource`.
    let raw_handle = unsafe { raw.CreateSharedHandle(&resource, None, GENERIC_ALL, None) }
        .expect("CreateSharedHandle unnamed");
    // SAFETY: `raw_handle` is a uniquely owned valid Win32 handle from `CreateSharedHandle`.
    let handle = unsafe { OwnedHandle::from_raw_handle(raw_handle) };
    SharedNtTex { _resource: resource, handle }
}

#[test]
fn shared_texture_last_import_path_reports_direct_and_copy_fallback() {
    let Some(gpu) = Gpu::headless_wgpu() else {
        return;
    };
    let (w, h) = (8u32, 8u32);
    let rect = [0.0, 0.0, w as f32, h as f32];
    let single = make_shared_nt_tex(&gpu.device, w, h, 1);
    let array = make_shared_nt_tex(&gpu.device, w, h, 2);

    let mut renderer = SurfaceRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba8Unorm);
    let surface = NativeSurface::new();
    assert_eq!(surface.last_import_path(), None);

    // 1. Eligible single-slice SharedTexture::direct_sample(true) reports Direct (batched path).
    surface
        .push_shared(
            SharedTexture::from_nt_handle(single.duplicate_handle(), w, h, Format::Bgra)
                .unwrap()
                .direct_sample(true),
            1,
        )
        .unwrap();
    let _ = render_into_on(
        &gpu.device,
        &gpu.queue,
        &mut renderer,
        &[draw(&surface, rect)],
        (w, h),
        rune_gpu::TextureFormat::Rgba8Unorm,
    );
    assert_eq!(surface.last_import_path(), Some(SurfaceImportPath::Direct));
    assert_eq!(renderer.windows_importer().unwrap().copies_encoded_count(), 0);

    // 2. Same texture with direct_sample(false) reports Copy.
    surface
        .push_shared(
            SharedTexture::from_nt_handle(single.duplicate_handle(), w, h, Format::Bgra)
                .unwrap()
                .direct_sample(false),
            2,
        )
        .unwrap();
    let _ = render_into_on(
        &gpu.device,
        &gpu.queue,
        &mut renderer,
        &[draw(&surface, rect)],
        (w, h),
        rune_gpu::TextureFormat::Rgba8Unorm,
    );
    assert_eq!(surface.last_import_path(), Some(SurfaceImportPath::Copy));
    assert_eq!(renderer.windows_importer().unwrap().copies_encoded_count(), 1);

    // 3. Ineligible multi-slice array with direct_sample(true) falls back to Copy and reports Copy.
    surface
        .push_shared(
            SharedTexture::from_nt_handle(array.duplicate_handle(), w, h, Format::Bgra)
                .unwrap()
                .direct_sample(true),
            3,
        )
        .unwrap();
    let _ = render_into_on(
        &gpu.device,
        &gpu.queue,
        &mut renderer,
        &[draw(&surface, rect)],
        (w, h),
        rune_gpu::TextureFormat::Rgba8Unorm,
    );
    assert_eq!(surface.last_import_path(), Some(SurfaceImportPath::Copy));
    assert_eq!(renderer.windows_importer().unwrap().copies_encoded_count(), 2);

    // 4. Ineligible D3D11 RT-only (DENY_SHADER_RESOURCE) via NT handle reports Copy.
    if let Some((_, luid)) = rune_gpu::d3d11_interop::d3d12_device_luid(&gpu.device)
        && let Ok(d3d11) = rune_gpu::d3d11_interop::create_d3d11_device_for_luid(luid, false, true)
    {
        let rt_desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: (D3D11_RESOURCE_MISC_SHARED.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0)
                as u32,
        };
        let mut rt_only: Option<ID3D11Texture2D> = None;
        // SAFETY: valid descriptor and out-pointer on live D3D11 device.
        if unsafe { d3d11.device.CreateTexture2D(&rt_desc, None, Some(&mut rt_only)) }.is_ok()
            && let Some(rt_only) = rt_only
            && let Ok(dxgi) = rt_only.cast::<IDXGIResource1>()
            // SAFETY: `rt_only` was created with `D3D11_RESOURCE_MISC_SHARED_NTHANDLE`.
            && let Ok(raw_h) = unsafe { dxgi.CreateSharedHandle(None, GENERIC_ALL, None) }
        {
            // SAFETY: `raw_h` is a uniquely owned valid Win32 handle from `CreateSharedHandle`.
            let owned = unsafe { OwnedHandle::from_raw_handle(raw_h) };
            surface
                .push_shared(
                    SharedTexture::from_nt_handle(owned, w, h, Format::Bgra)
                        .unwrap()
                        .direct_sample(true),
                    4,
                )
                .unwrap();
            let _ = render_into_on(
                &gpu.device,
                &gpu.queue,
                &mut renderer,
                &[draw(&surface, rect)],
                (w, h),
                rune_gpu::TextureFormat::Rgba8Unorm,
            );
            assert_eq!(surface.last_import_path(), Some(SurfaceImportPath::Copy));
            assert_eq!(renderer.windows_importer().unwrap().copies_encoded_count(), 3);
        }
    }

    // 5. Standalone SurfaceImporter::import (unbatched) reports Direct vs Copy too.
    let mut importer = SurfaceImporter::new(&gpu.device);
    let standalone_surface = NativeSurface::new();
    standalone_surface
        .push_shared(
            SharedTexture::from_nt_handle(single.duplicate_handle(), w, h, Format::Bgra)
                .unwrap()
                .direct_sample(true),
            1,
        )
        .unwrap();
    let imported = importer.import(&gpu.queue, &standalone_surface).unwrap().expect("imported");
    assert_eq!(standalone_surface.last_import_path(), Some(SurfaceImportPath::Direct));
    drop(imported);

    standalone_surface
        .push_shared(
            SharedTexture::from_nt_handle(array.duplicate_handle(), w, h, Format::Bgra)
                .unwrap()
                .direct_sample(true),
            2,
        )
        .unwrap();
    let imported = importer.import(&gpu.queue, &standalone_surface).unwrap().expect("imported");
    assert_eq!(standalone_surface.last_import_path(), Some(SurfaceImportPath::Copy));
    drop(imported);

    standalone_surface.clear();
    assert_eq!(standalone_surface.last_import_path(), None);
    importer.clear();
}

#[test]
fn duplicated_nt_handle_ring_hits_texture_cache_and_reports_direct() {
    let Some(gpu) = Gpu::headless_wgpu() else {
        return;
    };
    let (w, h) = (8u32, 8u32);
    let rect = [0.0, 0.0, w as f32, h as f32];

    let ring: Vec<SharedNtTex> = (0..3)
        .map(|_| make_shared_nt_tex(&gpu.device, w, h, 1))
        .collect();
    let mut renderer = SurfaceRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba8Unorm);
    let surface = NativeSurface::new();
    let total = 9usize;
    let released: Vec<Arc<AtomicUsize>> =
        (0..total).map(|_| Arc::new(AtomicUsize::new(0))).collect();

    for i in 0..total {
        let slot = &ring[i % ring.len()];
        let seq = (i + 1) as u64;
        let rel = Arc::clone(&released[i]);
        // Fresh duplicated OwnedHandle per frame -> fresh Arc<OwnedHandle> in from_nt_handle.
        let frame = SharedTexture::from_nt_handle(slot.duplicate_handle(), w, h, Format::Bgra)
            .unwrap()
            .direct_sample(true)
            .on_release(move || {
                rel.fetch_add(1, Ordering::SeqCst);
            });
        surface.push_shared(frame, seq).unwrap();
        let _ = render_into_on(
            &gpu.device,
            &gpu.queue,
            &mut renderer,
            &[draw(&surface, rect)],
            (w, h),
            rune_gpu::TextureFormat::Rgba8Unorm,
        );
        assert_eq!(surface.last_import_path(), Some(SurfaceImportPath::Direct));
        for (prev, cnt) in released[..i].iter().enumerate() {
            assert_eq!(cnt.load(Ordering::SeqCst), 1, "prev={prev} at i={i}");
        }
        assert_eq!(released[i].load(Ordering::SeqCst), 0, "active frame i={i}");
    }

    let imp = renderer.windows_importer().unwrap();
    assert_eq!(imp.copies_encoded_count(), 0);
    assert!(imp.copy_pool_counts().is_empty());
    assert_eq!(
        imp.source_wrap_count(),
        ring.len(),
        "duplicated NT handles from a 3-image ring must hit the texture cache"
    );
    assert_eq!(imp.cached_texture_count(), ring.len());

    // A distinct 4th texture at the same size must miss the cache (CompareObjectHandles == 0).
    let fourth = make_shared_nt_tex(&gpu.device, w, h, 1);
    surface
        .push_shared(
            SharedTexture::from_nt_handle(fourth.duplicate_handle(), w, h, Format::Bgra)
                .unwrap()
                .direct_sample(true),
            100,
        )
        .unwrap();
    let _ = render_into_on(
        &gpu.device,
        &gpu.queue,
        &mut renderer,
        &[draw(&surface, rect)],
        (w, h),
        rune_gpu::TextureFormat::Rgba8Unorm,
    );
    assert_eq!(surface.last_import_path(), Some(SurfaceImportPath::Direct));
    assert_eq!(renderer.windows_importer().unwrap().source_wrap_count(), ring.len() + 1);
    assert_eq!(released[total - 1].load(Ordering::SeqCst), 1);

    // Clearing the surface evicts all cached NT handles immediately.
    surface.clear();
    renderer.prepare(&gpu.device, &gpu.queue, &[], (w, h));
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    assert_eq!(renderer.windows_importer().unwrap().cached_texture_count(), 0);
}
