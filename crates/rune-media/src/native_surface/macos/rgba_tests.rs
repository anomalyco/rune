use std::sync::atomic::AtomicBool;

use objc2_core_foundation::CFNumber;
use objc2_io_surface::{
    kIOSurfaceBytesPerElement, kIOSurfaceHeight, kIOSurfacePixelFormat, kIOSurfaceWidth,
};

use super::super::super::gpu_tests::{Gpu, OFFSCREEN_FORMAT, draw, pixel, render};
use super::*;

const PIXEL: [u8; 4] = [224, 90, 71, 255];

fn rgba_surface(size: i32) -> CFRetained<IOSurfaceRef> {
    #[link(name = "IOSurface", kind = "framework")]
    unsafe extern "C" {
        fn IOSurfaceLock(buffer: &IOSurfaceRef, options: u32, seed: *mut u32) -> i32;
        fn IOSurfaceUnlock(buffer: &IOSurfaceRef, options: u32, seed: *mut u32) -> i32;
    }
    // SAFETY: static IOSurface keys, and a new surface written only under its lock.
    unsafe {
        let keys = [kIOSurfaceWidth, kIOSurfaceHeight, kIOSurfaceBytesPerElement, kIOSurfacePixelFormat];
        let values = [size, size, 4, RGBA as i32].map(CFNumber::new_i32);
        let properties = CFDictionary::<CFString, CFNumber>::from_slices(&keys, &values.each_ref().map(|v| &**v));
        let surface = IOSurfaceRef::new(properties.as_opaque()).unwrap();
        assert_eq!(IOSurfaceLock(&surface, 0, null_mut()), 0);
        let bytes = surface.bytes_per_row() * size as usize;
        let pixels = std::slice::from_raw_parts_mut(surface.base_address().as_ptr().cast::<u8>(), bytes);
        pixels.chunks_exact_mut(4).for_each(|p| p.copy_from_slice(&PIXEL));
        assert_eq!(IOSurfaceUnlock(&surface, 0, null_mut()), 0);
        surface
    }
}

#[test]
fn an_rgba_iosurface_is_drawn_in_place_and_released_once_the_gpu_is_done() {
    let check = |gpu: Gpu, backend: &str| {
        let released = Arc::new(AtomicBool::new(false));
        let flag = released.clone();
        let buffer = PixelBuffer::from_io_surface(&rgba_surface(8), ColorInfo::default())
            .unwrap()
            .on_release(move || flag.store(true, Ordering::SeqCst));
        assert_eq!(buffer.size().unwrap(), [8, 8]);
        let surface = NativeSurface::new();
        surface.push(buffer, 1).unwrap();
        let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let pixels = render(&gpu, &mut renderer, &[draw(&surface, [0.0, 0.0, 8.0, 8.0])], (8, 8));
        assert_eq!(pixel(&pixels, 8, 4, 4), PIXEL, "{backend}: red and blue keep their places");
        assert!(!released.load(Ordering::SeqCst), "{backend}: still shown");
        surface.clear();
        renderer.prepare(&gpu.device, &gpu.queue, &[], (8, 8));
        drop(renderer);
        gpu.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        assert!(released.load(Ordering::SeqCst), "{backend}");
    };
    if let Some(gpu) = Gpu::headless_wgpu() {
        check(gpu, "wgpu-hal");
    }
    #[cfg(feature = "metal-backend")]
    if let Some(gpu) = Gpu::try_new(rune_gpu::metal::instance()) {
        check(gpu, "native Metal");
    }
}

#[test]
fn rgba_iosurface_reuses_cached_mtl_texture_without_creating_cv_cache() {
    let Some(gpu) = Gpu::headless_wgpu() else {
        return;
    };
    let mut importer = Importer::new(&gpu.device).unwrap();
    let io = rgba_surface(8);
    let r1 = Arc::new(AtomicBool::new(false));
    let r2 = Arc::new(AtomicBool::new(false));
    let f1 = r1.clone();
    let f2 = r2.clone();
    let b1 = PixelBuffer::from_io_surface(&io, ColorInfo::default())
        .unwrap()
        .on_release(move || f1.store(true, Ordering::SeqCst));
    let b2 = PixelBuffer::from_io_surface(&io, ColorInfo::default())
        .unwrap()
        .on_release(move || f2.store(true, Ordering::SeqCst));
    let t1 = importer.import(&gpu.queue, &b1, Format::Bgra, [8, 8]).unwrap();
    let t2 = importer.import(&gpu.queue, &b2, Format::Bgra, [8, 8]).unwrap();
    assert_eq!(importer.io_textures.lock().unwrap().misses, 1);
    assert!(importer.cache.lock().unwrap().is_none(), "RGBA path must not create CVMetalTextureCache");
    drop((b1, t1));
    gpu.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    assert!(r1.load(Ordering::SeqCst), "cached MTLTexture must not pin per-frame on_release");
    assert!(!r2.load(Ordering::SeqCst));
    drop((b2, t2));
    gpu.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    assert!(r2.load(Ordering::SeqCst));
    importer.clear();
    assert!(importer.io_textures.lock().unwrap().is_empty());
}

#[test]
fn rgba_layout_validation_and_plain_io_surface_reject_non_default_frames() {
    // SAFETY: static IOSurface keys for an invalid 2-byte-per-element RGBA surface.
    let bad = unsafe {
        let keys = [kIOSurfaceWidth, kIOSurfaceHeight, kIOSurfaceBytesPerElement, kIOSurfacePixelFormat];
        let values = [8, 8, 2, RGBA as i32].map(CFNumber::new_i32);
        let props = CFDictionary::<CFString, CFNumber>::from_slices(&keys, &values.each_ref().map(|v| &**v));
        IOSurfaceRef::new(props.as_opaque()).unwrap()
    };
    assert!(PixelBuffer::from_io_surface(&bad, ColorInfo::default()).is_err());

    let surface = NativeSurface::new();
    let pb = PixelBuffer::from_io_surface(&rgba_surface(8), ColorInfo::default()).unwrap();
    let cropped = crate::frame::VideoFrame::builder_from_gpu(GpuFrame::from_pixel_buffer(pb.clone()), 1)
        .unwrap()
        .crop(crate::frame::CropRect::new(0, 0, 6, 8))
        .unwrap()
        .build();
    surface.push_video_frame(&cropped);
    assert!(surface.plain_io_surface().is_none(), "cropped frame must not go on CALayer");

    let anamorphic = crate::frame::VideoFrame::builder_from_gpu(GpuFrame::from_pixel_buffer(pb.clone()), 2)
        .unwrap()
        .sample_aspect(crate::frame::SampleAspect::new(4, 3).unwrap())
        .build();
    surface.push_video_frame(&anamorphic);
    assert!(surface.plain_io_surface().is_none(), "non-square PAR must not go on CALayer");

    pb.tag_io_surface_srgb();
    pb.tag_io_surface_srgb();
    PixelBuffer::clear_tagged_io_surfaces();
}

#[test]
fn replaced_pixel_buffer_release_waits_for_replacement_submission() {
    let check = |gpu: Gpu| {
        let surface = NativeSurface::new();
        let r1 = Arc::new(AtomicBool::new(false));
        let f1 = r1.clone();
        let b1 = PixelBuffer::from_io_surface(&rgba_surface(8), ColorInfo::default())
            .unwrap()
            .on_release(move || f1.store(true, Ordering::SeqCst));
        surface.push(b1, 1).unwrap();
        let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let d = [draw(&surface, [0.0, 0.0, 8.0, 8.0])];
        let _ = render(&gpu, &mut renderer, &d, (8, 8));
        gpu.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();

        let b2 = PixelBuffer::from_io_surface(&rgba_surface(8), ColorInfo::default()).unwrap();
        surface.push(b2, 2).unwrap();
        renderer.prepare(&gpu.device, &gpu.queue, &d, (8, 8));
        assert!(!r1.load(Ordering::SeqCst), "F1 must stay held until F2 is submitted and done");

        let _ = render(&gpu, &mut renderer, &d, (8, 8));
        gpu.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        assert!(r1.load(Ordering::SeqCst), "F1 must release once F2 completes");
    };
    if let Some(gpu) = Gpu::headless_wgpu() {
        check(gpu);
    }
    #[cfg(feature = "metal-backend")]
    if let Some(gpu) = Gpu::try_new(rune_gpu::metal::instance()) {
        check(gpu);
    }
}
