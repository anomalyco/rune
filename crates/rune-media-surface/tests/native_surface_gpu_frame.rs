//! Verifies that `GpuFrame`, `GpuFrameHandle`, `GpuFrameContract`, and `NativeSurface`'s unified
//! `push_gpu_frame` / `push_gpu_frame_oriented` APIs are publicly accessible from outside
//! `rune_media_surface` without `unsafe`.

#![forbid(unsafe_code)]

use rune_media_surface::native_surface::{
    ColorInfo, FenceWaitMode, GpuFrame, GpuFrameContract, GpuFrameHandle, NativeSurface, Orient,
    ProducerFence,
};

#[allow(dead_code)]
fn submit_shared_path(
    surface: &NativeSurface,
    frame: GpuFrame,
    seq: u64,
    orient: Orient,
) -> Result<(), String> {
    let _handle: &GpuFrameHandle = frame.handle();
    surface.push_gpu_frame(frame.with_orient(orient).with_color(ColorInfo::default()), seq)
}

#[allow(dead_code)]
fn attach_optional_fence(frame: GpuFrame, fence: Option<ProducerFence>) -> GpuFrame {
    match fence {
        Some(f) => frame.with_producer_fence(f.with_wait_mode(FenceWaitMode::DeferUntilSignaled)),
        None => frame,
    }
}

#[test]
fn public_gpu_frame_contract_matches_surface() {
    let contract: GpuFrameContract = GpuFrame::contract();
    assert_eq!(contract, NativeSurface::gpu_frame_contract());
    assert_eq!(contract, GpuFrameContract::current());
    assert_eq!(FenceWaitMode::default(), FenceWaitMode::GpuOrDefer);
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
#[test]
fn public_push_gpu_frame_macos() {
    use rune_media_surface::native_surface::{ColorGamut, Matrix, Transfer, macos::PixelBuffer, synthetic};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let surface = NativeSurface::new();
    let released = Arc::new(AtomicUsize::new(0));
    let r = released.clone();
    let frame = GpuFrame::from(PixelBuffer::from_bytes(&synthetic(16, 8, 1)).unwrap())
        .on_release(move || {
            r.fetch_add(1, Ordering::SeqCst);
        });
    submit_shared_path(&surface, frame, 7, Orient::ROTATE_90_CW).unwrap();
    let latest = surface.latest().unwrap();
    assert_eq!(latest.id, 7);
    assert_eq!(latest.orient, Orient::ROTATE_90_CW);
    drop(latest);
    surface.clear();
    assert_eq!(released.load(Ordering::SeqCst), 1);

    let second = GpuFrame::from_pixel_buffer(
        PixelBuffer::from_bytes(&synthetic(16, 8, 2))
            .unwrap()
            .with_color(ColorInfo {
                matrix: Matrix::Bt2020,
                transfer: Transfer::Pq,
                gamut: ColorGamut::Bt2020,
            })
            .with_hdr_peak_nits(2000.0),
    );
    surface.push_gpu_frame_oriented(second, 8, Orient::FLIP_H).unwrap();
    let latest = surface.latest().unwrap();
    assert_eq!(latest.orient, Orient::FLIP_H);
    assert_eq!(latest.color.transfer, Transfer::Pq);

    // Compile-check safe zero-copy CVPixelBuffer / IOSurfaceRef constructors under #![forbid(unsafe_code)].
    let _cv_ctor: fn(
        rune_media_surface::native_surface::macos::CFRetained<
            rune_media_surface::native_surface::macos::CVPixelBuffer,
        >,
    ) -> Result<PixelBuffer, String> = PixelBuffer::new;
    let _cv_color_ctor: fn(
        rune_media_surface::native_surface::macos::CFRetained<
            rune_media_surface::native_surface::macos::CVPixelBuffer,
        >,
        ColorInfo,
    ) -> Result<PixelBuffer, String> = PixelBuffer::new_with_color;
    let _io_ctor: fn(
        &rune_media_surface::native_surface::macos::IOSurfaceRef,
        ColorInfo,
    ) -> Result<PixelBuffer, String> = PixelBuffer::from_io_surface;
    let _gf_cv: fn(
        rune_media_surface::native_surface::macos::CFRetained<
            rune_media_surface::native_surface::macos::CVPixelBuffer,
        >,
    ) -> Result<GpuFrame, String> = GpuFrame::from_cv_pixel_buffer;
    let _gf_io: fn(
        &rune_media_surface::native_surface::macos::IOSurfaceRef,
        ColorInfo,
    ) -> Result<GpuFrame, String> = GpuFrame::from_io_surface;
}

#[cfg(target_os = "windows")]
#[test]
fn public_push_gpu_frame_windows() {
    use rune_media_surface::native_surface::{ColorGamut, Format, Matrix, Transfer, windows::SharedTexture};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let surface = NativeSurface::new();
    let released = Arc::new(AtomicUsize::new(0));
    let r = released.clone();
    let frame = GpuFrame::from(
        SharedTexture::named("rune-public-gpu-frame", 16, 8).release_fence("rune-fence", 7),
    )
    .on_release(move || {
        r.fetch_add(1, Ordering::SeqCst);
    });
    submit_shared_path(&surface, frame, 7, Orient::ROTATE_90_CW).unwrap();
    let latest = surface.latest().unwrap();
    assert_eq!(latest.id, 7);
    assert_eq!(latest.orient, Orient::ROTATE_90_CW);
    drop(latest);
    surface.clear();
    assert_eq!(released.load(Ordering::SeqCst), 1);

    let hdr = ColorInfo {
        matrix: Matrix::Bt2020,
        transfer: Transfer::Pq,
        gamut: ColorGamut::Bt2020,
    };
    let second = GpuFrame::from_shared_texture(
        SharedTexture::named("rune-public-gpu-frame", 16, 8)
            .with_format(Format::P010Video)
            .with_full_range(false)
            .with_color(hdr)
            .with_hdr_peak_nits(2000.0)
            .array_slice(1),
    );
    surface.push_gpu_frame_oriented(second, 8, Orient::FLIP_H).unwrap();
    let latest = surface.latest().unwrap();
    assert_eq!(latest.orient, Orient::FLIP_H);
    assert_eq!(latest.format, Format::P010Video);
    assert_eq!(latest.color, hdr);

    // Compile-check safe zero-copy Windows constructors and D3d11FrameBridge under #![forbid(unsafe_code)].
    use rune_media_surface::native_surface::windows::{
        D3d11FrameBridge, ID3D11Device, ID3D11Texture2D, ID3D12Resource,
    };
    let _nt_ctor: fn(std::os::windows::io::OwnedHandle, u32, u32, Format) -> Result<SharedTexture, String> =
        SharedTexture::from_nt_handle;
    let _d3d11_ctor: fn(&ID3D11Texture2D, u32) -> Result<SharedTexture, String> =
        SharedTexture::from_d3d11_texture;
    let _d3d12_ctor: fn(&ID3D12Resource, u32) -> Result<SharedTexture, String> =
        SharedTexture::from_d3d12_resource;
    let _bridge_ctor: fn(&ID3D11Device) -> Result<D3d11FrameBridge, String> =
        D3d11FrameBridge::new;
    let _gf_nt: fn(std::os::windows::io::OwnedHandle, u32, u32, Format) -> Result<GpuFrame, String> =
        GpuFrame::from_nt_handle;
    let _gf_11: fn(&ID3D11Texture2D, u32) -> Result<GpuFrame, String> =
        GpuFrame::from_d3d11_texture;
    let _gf_12: fn(&ID3D12Resource, u32) -> Result<GpuFrame, String> =
        GpuFrame::from_d3d12_resource;
}

#[cfg(target_os = "linux")]
#[test]
fn public_push_gpu_frame_linux() {
    use rune_media_surface::native_surface::linux::{
        DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR, Dmabuf, DmabufBuffer, DmabufPlane,
    };
    use std::os::fd::OwnedFd;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let make = |tag: u32| {
        let path = std::env::temp_dir()
            .join(format!("rune-gpu-frame-ext-{}-{tag}.bin", std::process::id()));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        file.set_len(16 * 4 * 8).unwrap();
        std::fs::remove_file(&path).unwrap();
        let plane = DmabufPlane {
            fd: OwnedFd::from(file),
            offset: 0,
            stride: 64,
            modifier: DRM_FORMAT_MOD_LINEAR,
        };
        Dmabuf::new(Arc::new(DmabufBuffer::new(plane, [16, 8], DRM_FORMAT_ARGB8888).unwrap()))
    };

    let surface = NativeSurface::new();
    let released = Arc::new(AtomicUsize::new(0));
    let r = released.clone();
    let frame = GpuFrame::from(make(1)).on_release(move || {
        r.fetch_add(1, Ordering::SeqCst);
    });
    submit_shared_path(&surface, frame, 7, Orient::ROTATE_90_CW).unwrap();
    let latest = surface.latest().unwrap();
    assert_eq!(latest.id, 7);
    assert_eq!(latest.orient, Orient::ROTATE_90_CW);
    drop(latest);
    surface.clear();
    assert_eq!(released.load(Ordering::SeqCst), 1);

    let second = GpuFrame::from_dmabuf(make(2).with_hdr_peak_nits(1500.0));
    surface.push_gpu_frame_oriented(second, 8, Orient::FLIP_H).unwrap();
    assert_eq!(surface.latest().unwrap().orient, Orient::FLIP_H);
}
