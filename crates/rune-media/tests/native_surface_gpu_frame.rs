//! Verifies that `GpuFrame`, `GpuFrameHandle`, `GpuFrameContract`, and `NativeSurface`'s unified
//! `push_gpu_frame` / `push_gpu_frame_oriented` APIs are publicly accessible from outside
//! `rune_media` without `unsafe`.

#![forbid(unsafe_code)]

use rune_media::native_surface::{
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

#[test]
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

#[cfg(target_os = "macos")]
#[test]
fn public_push_gpu_frame_macos() {
    use rune_media::native_surface::{macos::PixelBuffer, synthetic};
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

    let second = GpuFrame::from_pixel_buffer(PixelBuffer::from_bytes(&synthetic(16, 8, 2)).unwrap());
    surface.push_gpu_frame_oriented(second, 8, Orient::FLIP_H).unwrap();
    assert_eq!(surface.latest().unwrap().orient, Orient::FLIP_H);
}

#[cfg(target_os = "windows")]
#[test]
fn public_push_gpu_frame_windows() {
    use rune_media::native_surface::windows::SharedTexture;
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

    let second = GpuFrame::from_shared_texture(SharedTexture::named("rune-public-gpu-frame", 16, 8));
    surface.push_gpu_frame_oriented(second, 8, Orient::FLIP_H).unwrap();
    assert_eq!(surface.latest().unwrap().orient, Orient::FLIP_H);
}

#[cfg(target_os = "linux")]
#[test]
fn public_push_gpu_frame_linux() {
    use rune_media::native_surface::linux::{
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

    let second = GpuFrame::from_dmabuf(make(2));
    surface.push_gpu_frame_oriented(second, 8, Orient::FLIP_H).unwrap();
    assert_eq!(surface.latest().unwrap().orient, Orient::FLIP_H);
}
