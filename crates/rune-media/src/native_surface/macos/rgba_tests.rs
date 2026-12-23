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
