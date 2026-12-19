#![forbid(unsafe_code)]

use std::sync::Arc;

use super::super::FrameData;
#[cfg(feature = "png")]
use crate::ColorGamut;
use crate::Pixels;

#[cfg(feature = "png")]
fn decode_rgba(png: &[u8]) -> (u32, u32, Vec<u8>) {
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"), "missing PNG signature");
    let dec = rune_codecs::png::decode_rgba8(png, rune_codecs::DecodeLimits::default())
        .expect("decode PNG RGBA8");
    assert_eq!(dec.info.color_type, rune_codecs::png::ColorType::Rgba);
    assert_eq!(dec.info.bit_depth, rune_codecs::png::BitDepth::Eight);
    assert_eq!(dec.info.srgb, Some(rune_codecs::png::SrgbIntent::Perceptual));
    (dec.info.width, dec.info.height, dec.pixels)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    use std::pin::pin;
    use std::task::{Context, Poll, Wake, Waker};
    use std::thread::{self, Thread};

    struct ThreadWaker(Thread);
    impl Wake for ThreadWaker {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
        fn wake_by_ref(self: &Arc<Self>) {
            self.0.unpark();
        }
    }

    let waker = Waker::from(Arc::new(ThreadWaker(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut fut = pin!(fut);
    loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(out) => return out,
            Poll::Pending => thread::park(),
        }
    }
}

#[test]
fn empty_and_released_gpu_only_pixels_reject_png_encode() {
    let empty = Pixels::new();
    assert!(empty.to_png().is_err(), "empty Pixels::to_png must Err");
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    assert!(block_on(empty.to_png_async()).is_err(), "empty Pixels::to_png_async must Err");

    let gpu_only = Pixels::from_rgba_gpu_only(2, 1, vec![10, 20, 30, 255, 40, 50, 60, 128]);
    let leased = {
        let frame = gpu_only.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
        match &frame.data {
            FrameData::RgbaGpuOnly { bytes: Some(b), .. } => Arc::clone(b),
            _ => panic!("expected resident RgbaGpuOnly"),
        }
    };
    leased.release();
    assert!(gpu_only.to_png().is_err(), "released GPU-only Pixels::to_png must Err");
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    assert!(
        block_on(gpu_only.to_png_async()).is_err(),
        "released GPU-only Pixels::to_png_async must Err"
    );
}

#[cfg(feature = "png")]
#[test]
fn to_png_roundtrips_owned_shared_and_gpu_only_straight_alpha() {
    // Include opaque, translucent, and non-zero RGB under alpha == 0.
    let rgba = vec![
        255, 0, 12, 255,
        17, 128, 240, 128,
        99, 77, 55, 0,
        0, 255, 0, 255,
    ];

    let owned = Pixels::from_rgba(2, 2, rgba.clone());
    assert_eq!(decode_rgba(&owned.to_png().expect("owned to_png")), (2, 2, rgba.clone()));

    let shared = Pixels::from_shared(2, 2, Arc::from(rgba.as_slice()));
    assert_eq!(decode_rgba(&shared.to_png().expect("shared to_png")), (2, 2, rgba.clone()));

    let gpu_only = Pixels::from_rgba_gpu_only(2, 2, rgba.clone());
    assert_eq!(decode_rgba(&gpu_only.to_png().expect("gpu_only to_png")), (2, 2, rgba));
}

#[cfg(feature = "png")]
#[test]
fn to_png_converts_display_p3_and_mip_frames_matching_to_rgba() {
    let p3 = Pixels::new();
    p3.set_gamut(2, 1, vec![255, 0, 0, 255, 0, 200, 50, 180], ColorGamut::DisplayP3);
    let expected = p3.to_rgba().expect("DisplayP3 to_rgba");
    let png = p3.to_png().expect("DisplayP3 to_png");
    assert_eq!(decode_rgba(&png), expected);

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        let seed = crate::encode_png_rgba8(2, 1, &[20, 140, 220, 255, 200, 80, 40, 128])
            .expect("seed png");
        let decoded = crate::decode(&seed).expect("decode seed png");
        let mips = Pixels::new();
        {
            let mut frame = mips.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            frame.width = 2;
            frame.height = 1;
            frame.data = FrameData::Mips(Arc::new(decoded));
        }
        let expected_mips = mips.to_rgba().expect("mips to_rgba");
        assert_eq!(decode_rgba(&mips.to_png().expect("mips to_png")), expected_mips);
    }
}

#[cfg(all(feature = "png", not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[test]
fn to_png_async_roundtrips_owned_and_shared_pixels() {
    let rgba = vec![12, 34, 56, 255, 78, 90, 123, 64];
    let owned = Pixels::from_rgba(2, 1, rgba.clone());
    let shared = Pixels::from_shared(2, 1, Arc::from(rgba.as_slice()));

    let owned_png = block_on(owned.to_png_async()).expect("owned to_png_async");
    let shared_png = block_on(shared.to_png_async()).expect("shared to_png_async");
    assert_eq!(decode_rgba(&owned_png), (2, 1, rgba.clone()));
    assert_eq!(decode_rgba(&shared_png), (2, 1, rgba));
}

#[cfg(not(feature = "png"))]
#[test]
fn to_png_reports_missing_png_feature() {
    let px = Pixels::from_rgba(1, 1, vec![255, 0, 0, 255]);
    let err = px.to_png().expect_err("to_png must Err when png feature is disabled");
    assert!(err.0.contains("png"), "expected feature error naming png, got: {}", err.0);

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        let err = block_on(px.to_png_async())
            .expect_err("to_png_async must Err when png feature is disabled on native");
        assert!(err.0.contains("png"), "expected feature error naming png, got: {}", err.0);
    }
}