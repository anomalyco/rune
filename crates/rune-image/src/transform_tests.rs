//! Unit and off-thread tests for `decode_rgba_scaled`, `crop_and_encode`, and `to_png`.

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};

use crate::decode::orient::Orientation;
use crate::{
    CropRect, EncodeFormat, ImageLimits, crop_and_encode, decode_rgba_scaled, encode_png_rgba8,
    to_png,
};

struct ThreadWaker(Thread);

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
}

fn block_on<F: Future>(fut: F) -> F::Output {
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

fn crc32(kind: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in kind.iter().chain(data.iter()) {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn tiff_exif_orientation(orient: u16) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"II");
    out.extend_from_slice(&42u16.to_le_bytes());
    out.extend_from_slice(&8u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&0x0112u16.to_le_bytes()); // Orientation
    out.extend_from_slice(&3u16.to_le_bytes()); // SHORT
    out.extend_from_slice(&1u32.to_le_bytes()); // count
    out.extend_from_slice(&orient.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // next IFD
    out
}

fn inject_exif_after_ihdr(png: &[u8], exif: &[u8]) -> Vec<u8> {
    // 8-byte PNG signature + 4-byte length + 4-byte "IHDR" + 13-byte data + 4-byte CRC = 33 bytes.
    let mut out = Vec::with_capacity(png.len() + exif.len() + 12);
    out.extend_from_slice(&png[..33]);
    out.extend_from_slice(&(exif.len() as u32).to_be_bytes());
    out.extend_from_slice(b"eXIf");
    out.extend_from_slice(exif);
    out.extend_from_slice(&crc32(b"eXIf", exif).to_be_bytes());
    out.extend_from_slice(&png[33..]);
    out
}

fn distinct_rgba(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            out.extend_from_slice(&[
                ((x * 53 + 17) & 0xFF) as u8,
                ((y * 97 + 31) & 0xFF) as u8,
                (((x + y * 4) * 29 + 7) & 0xFF) as u8,
                255,
            ]);
        }
    }
    out
}

#[test]
fn all_eight_exif_orientations_upright_and_crop_in_upright_space() {
    let (w, h) = (4u32, 2u32);
    let raw = distinct_rgba(w, h);
    let base_png = encode_png_rgba8(w, h, &raw).expect("encode base png");

    for code in 1u8..=8 {
        let png = inject_exif_after_ihdr(&base_png, &tiff_exif_orientation(u16::from(code)));
        let (exp_w, exp_h, exp_rgba) = Orientation::from_exif(code)
            .unwrap()
            .apply_rgba(w, h, raw.clone())
            .expect("apply orientation");

        let (got_w, got_h, got_rgba) =
            block_on(decode_rgba_scaled(png.clone(), 16, ImageLimits::new()))
                .expect("decode upright");
        assert_eq!(
            (got_w, got_h, &got_rgba),
            (exp_w, exp_h, &exp_rgba),
            "orient {code}"
        );

        // Crop a 1x1 pixel at the bottom-right corner of the upright image and round-trip via PNG.
        let rect = CropRect::new(exp_w - 1, exp_h - 1, 1, 1);
        let cropped_png = block_on(crop_and_encode(
            png,
            Some(rect),
            16,
            EncodeFormat::Png,
            ImageLimits::new(),
        ))
        .expect("crop_and_encode png");
        let (cw, ch, crgba) =
            block_on(decode_rgba_scaled(cropped_png, 16, ImageLimits::new())).expect("redecode");
        assert_eq!((cw, ch), (1, 1), "orient {code} cropped size");
        let last = &exp_rgba[((exp_h - 1) * exp_w + (exp_w - 1)) as usize * 4..];
        assert_eq!(&crgba[..], &last[..4], "orient {code} cropped pixel");
    }
}

#[test]
fn decode_scaled_and_crop_and_encode_respect_max_side_and_limits() {
    let rgba = vec![120u8, 60, 200, 255].repeat(16 * 8);
    let png = encode_png_rgba8(16, 8, &rgba).expect("encode 16x8 png");

    // Downscales 16x8 -> 8x4 without upscaling.
    let (w, h, out) = block_on(decode_rgba_scaled(png.clone(), 8, ImageLimits::new())).unwrap();
    assert_eq!((w, h), (8, 4));
    assert_eq!(out.len(), 8 * 4 * 4);

    // No upscale when max_side > longest side.
    let (w, h, _) = block_on(decode_rgba_scaled(png.clone(), 64, ImageLimits::new())).unwrap();
    assert_eq!((w, h), (16, 8));

    // Source exceeds limits -> rejected.
    let tiny_src = ImageLimits::new().with_max_side(4).with_max_source_side(4);
    assert!(block_on(decode_rgba_scaled(png.clone(), 2, tiny_src)).is_err());

    // Source allowed via max_source_side, crop + scale fits smaller output max_side.
    let split = ImageLimits::new().with_max_side(4).with_max_source_side(16);
    let cropped = block_on(crop_and_encode(
        png.clone(),
        Some(CropRect::new(4, 0, 8, 8)),
        4,
        EncodeFormat::Png,
        split,
    ))
    .expect("split source/output limits");
    let (cw, ch, _) = block_on(decode_rgba_scaled(cropped, 16, ImageLimits::new())).unwrap();
    assert_eq!((cw, ch), (4, 4));

    // Cropped output exceeding output limit is rejected.
    assert!(
        block_on(crop_and_encode(
            png.clone(),
            Some(CropRect::new(0, 0, 8, 8)),
            8,
            EncodeFormat::Png,
            split,
        ))
        .is_err()
    );

    // Encoded byte cap enforced before decode.
    let small_bytes = ImageLimits::new().with_max_encoded_bytes(8);
    assert!(block_on(decode_rgba_scaled(png.clone(), 16, small_bytes)).is_err());
    assert!(
        block_on(crop_and_encode(
            png.clone(),
            None,
            16,
            EncodeFormat::Png,
            small_bytes
        ))
        .is_err()
    );

    // Invalid inputs: zero max_side, empty bytes, zero-area/out-of-bounds/overflowing crop, bad JPEG quality, SVG.
    assert!(block_on(decode_rgba_scaled(png.clone(), 0, ImageLimits::new())).is_err());
    assert!(block_on(decode_rgba_scaled(Vec::new(), 16, ImageLimits::new())).is_err());
    assert!(
        block_on(decode_rgba_scaled(
            b"<svg/>".to_vec(),
            16,
            ImageLimits::new()
        ))
        .is_err()
    );
    for bad_rect in [
        CropRect::new(0, 0, 0, 4),
        CropRect::new(0, 0, 4, 0),
        CropRect::new(10, 0, 8, 4),
        CropRect::new(0, 6, 4, 4),
        CropRect::new(u32::MAX, 0, 2, 1),
        CropRect::new(0, u32::MAX, 1, 2),
    ] {
        assert!(
            block_on(crop_and_encode(
                png.clone(),
                Some(bad_rect),
                16,
                EncodeFormat::Png,
                ImageLimits::new(),
            ))
            .is_err(),
            "expected error for {bad_rect:?}"
        );
    }
    assert!(
        block_on(crop_and_encode(
            png.clone(),
            None,
            16,
            EncodeFormat::jpeg(0),
            ImageLimits::new()
        ))
        .is_err()
    );
    assert!(
        block_on(crop_and_encode(
            png,
            None,
            16,
            EncodeFormat::jpeg(101),
            ImageLimits::new()
        ))
        .is_err()
    );
}

#[test]
fn to_png_and_matte_flattening_and_formats() {
    let rgba = vec![
        200u8, 100, 50, 255, 0, 0, 0, 0, 100, 200, 0, 128, 10, 20, 30, 255,
    ];
    let png = block_on(to_png(2, 2, rgba.clone())).expect("to_png");
    let (w, h, back) = block_on(decode_rgba_scaled(png.clone(), 8, ImageLimits::new())).unwrap();
    assert_eq!((w, h, &back), (2, 2, &rgba));

    // Invalid to_png inputs rejected without panic.
    assert!(block_on(to_png(0, 2, Vec::new())).is_err());
    assert!(block_on(to_png(2, 2, vec![0u8; 4])).is_err());
    assert!(block_on(to_png(u32::MAX, u32::MAX, Vec::new())).is_err());

    // Straight-alpha matte flattening (opaque, transparent, ~50% alpha).
    let flat_white = super::native::flatten_rgba_to_rgb(2, 2, &back, [255, 255, 255]).unwrap();
    assert_eq!(&flat_white[0..3], &[200, 100, 50]);
    assert_eq!(&flat_white[3..6], &[255, 255, 255]);
    assert_eq!(&flat_white[6..9], &[177, 227, 127]);
    assert_eq!(&flat_white[9..12], &[10, 20, 30]);
    assert_eq!(
        EncodeFormat::jpeg(85),
        EncodeFormat::Jpeg {
            quality: 85,
            matte: [255, 255, 255]
        }
    );

    #[cfg(feature = "webp")]
    {
        let webp = block_on(crop_and_encode(
            png.clone(),
            None,
            8,
            EncodeFormat::Webp,
            ImageLimits::new(),
        ))
        .expect("crop_and_encode webp");
        assert!(webp.starts_with(b"RIFF") && &webp[8..12] == b"WEBP");
    }

    let jpeg_res = block_on(crop_and_encode(
        png,
        None,
        8,
        EncodeFormat::jpeg(90),
        ImageLimits::new(),
    ));
    #[cfg(feature = "jpeg-encode")]
    assert!(
        jpeg_res
            .expect("crop_and_encode jpeg")
            .starts_with(&[0xFF, 0xD8])
    );
    #[cfg(not(feature = "jpeg-encode"))]
    assert!(jpeg_res.unwrap_err().0.contains("jpeg-encode"));
}

#[test]
fn web_preflight_enforces_max_source_alloc_and_fails_closed() {
    let rgba = vec![10u8, 20, 30, 255].repeat(16 * 8);
    let png = encode_png_rgba8(16, 8, &rgba).expect("encode 16x8 png");

    // 16 * 8 * 4 = 512 bytes; 256-byte max_source_alloc must reject both uncropped and cropped.
    let tight = ImageLimits::new()
        .with_max_side(4)
        .with_max_source_side(16)
        .with_max_source_pixels(256)
        .with_max_source_alloc(256);
    assert!(super::preflight_web_source(&png, None, 4, tight).is_err());
    assert!(super::preflight_web_source(&png, Some(CropRect::new(0, 0, 4, 4)), 4, tight).is_err());

    // Raised max_source_pixels without raising max_source_alloc still enforces inherited alloc cap.
    let inherited = ImageLimits::new()
        .with_max_side(8)
        .with_max_alloc(256)
        .with_max_source_side(16)
        .with_max_source_pixels(256);
    assert!(super::preflight_web_source(&png, None, 4, inherited).is_err());

    // Exact 512-byte budget passes and computes resize target for uncropped encodes.
    let exact = tight.with_max_source_alloc(512);
    let ok = super::preflight_web_source(&png, None, 4, exact).expect("exact budget");
    assert_eq!(ok.mime, "image/png");
    assert_eq!(ok.resize, (4, 2));

    // Cropped request does not pre-resize, and rejects out-of-bounds crop before decode.
    let cropped = super::preflight_web_source(&png, Some(CropRect::new(0, 0, 8, 4)), 4, exact)
        .expect("cropped preflight");
    assert_eq!(cropped.resize, (0, 0));
    assert!(super::preflight_web_source(&png, Some(CropRect::new(12, 0, 8, 4)), 4, exact).is_err());

    // Output exceeding output max_side is rejected pre-decode even when source fits.
    assert!(super::preflight_web_source(&png, None, 8, exact).is_err());

    // Unparseable, truncated, and empty payloads fail closed.
    assert!(super::preflight_web_source(b"not-an-image", None, 4, ImageLimits::new()).is_err());
    assert!(super::preflight_web_source(&png[..16], None, 4, ImageLimits::new()).is_err());
}

#[test]
fn native_pool_bounds_concurrency_and_cancels_queued_and_running_futures() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Barrier, Mutex};

    let cap = super::pool::default_max_workers();
    assert!((1..=super::pool::MAX_WORKERS).contains(&cap));

    static TEST_POOL: Mutex<super::pool::TransformQueue> =
        Mutex::new(super::pool::TransformQueue::new());
    let waker = Waker::from(Arc::new(ThreadWaker(thread::current())));
    let mut cx = Context::from_waker(&waker);

    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let enter = Arc::new(Barrier::new(3));
    let release = Arc::new(Barrier::new(3));

    let spawn_blocking = |id: usize| {
        let (active, peak, enter, release) = (
            Arc::clone(&active),
            Arc::clone(&peak),
            Arc::clone(&enter),
            Arc::clone(&release),
        );
        Box::pin(super::pool::run_in(&TEST_POOL, 2, move |_| {
            let cur = active.fetch_add(1, Ordering::AcqRel) + 1;
            peak.fetch_max(cur, Ordering::AcqRel);
            enter.wait();
            release.wait();
            active.fetch_sub(1, Ordering::AcqRel);
            Ok(id)
        }))
    };

    let mut f1 = spawn_blocking(1);
    let mut f2 = spawn_blocking(2);
    assert!(matches!(f1.as_mut().poll(&mut cx), Poll::Pending));
    assert!(matches!(f2.as_mut().poll(&mut cx), Poll::Pending));
    enter.wait();
    assert_eq!(peak.load(Ordering::Acquire), 2);

    // Queue two more futures while both workers are busy, then drop them before they start.
    let queued_ran = Arc::new(AtomicUsize::new(0));
    let payload = Arc::new(42u8);
    let weak = Arc::downgrade(&payload);
    let qr1 = Arc::clone(&queued_ran);
    let mut f3 = Box::pin(super::pool::run_in(&TEST_POOL, 2, move |_| {
        let _keep = payload;
        qr1.fetch_add(1, Ordering::AcqRel);
        Ok(3usize)
    }));
    let qr2 = Arc::clone(&queued_ran);
    let mut f4 = Box::pin(super::pool::run_in(&TEST_POOL, 2, move |_| {
        qr2.fetch_add(1, Ordering::AcqRel);
        Ok(4usize)
    }));
    assert!(matches!(f3.as_mut().poll(&mut cx), Poll::Pending));
    assert!(matches!(f4.as_mut().poll(&mut cx), Poll::Pending));
    drop(f3);
    drop(f4);
    assert_eq!(weak.strong_count(), 0, "dropped queued job must be evicted");

    // Enqueue two more live tasks; total peak concurrency must stay at 2 after f1/f2 finish.
    let spawn_fast = |id: usize| {
        let (active, peak) = (Arc::clone(&active), Arc::clone(&peak));
        Box::pin(super::pool::run_in(&TEST_POOL, 2, move |_| {
            let cur = active.fetch_add(1, Ordering::AcqRel) + 1;
            peak.fetch_max(cur, Ordering::AcqRel);
            active.fetch_sub(1, Ordering::AcqRel);
            Ok(id)
        }))
    };
    let mut f5 = spawn_fast(5);
    let mut f6 = spawn_fast(6);
    assert!(matches!(f5.as_mut().poll(&mut cx), Poll::Pending));
    assert!(matches!(f6.as_mut().poll(&mut cx), Poll::Pending));

    release.wait();
    assert_eq!(block_on(f1).unwrap(), 1);
    assert_eq!(block_on(f2).unwrap(), 2);
    assert_eq!(block_on(f5).unwrap(), 5);
    assert_eq!(block_on(f6).unwrap(), 6);
    assert_eq!(peak.load(Ordering::Acquire), 2);
    assert_eq!(queued_ran.load(Ordering::Acquire), 0);

    // Dropping an in-flight future flips its cancellation flag.
    let started = Arc::new(Barrier::new(2));
    let cont = Arc::new(Barrier::new(2));
    let done = Arc::new(Barrier::new(2));
    let saw_cancel = Arc::new(AtomicBool::new(false));
    let (s2, c2, d2, sc2) = (
        Arc::clone(&started),
        Arc::clone(&cont),
        Arc::clone(&done),
        Arc::clone(&saw_cancel),
    );
    let mut fm = Box::pin(super::pool::run_in(&TEST_POOL, 2, move |cancel| {
        s2.wait();
        c2.wait();
        sc2.store(cancel.load(Ordering::Acquire), Ordering::Release);
        d2.wait();
        Ok(())
    }));
    assert!(matches!(fm.as_mut().poll(&mut cx), Poll::Pending));
    started.wait();
    drop(fm);
    cont.wait();
    done.wait();
    assert!(saw_cancel.load(Ordering::Acquire));

    // Straight-alpha PNG round-trip preserves non-zero RGB under alpha == 0.
    let transparent_rgb = vec![200u8, 120, 40, 0, 15, 25, 35, 1];
    let png = block_on(to_png(2, 1, transparent_rgb.clone())).expect("to_png");
    let (_, _, back) = block_on(decode_rgba_scaled(png, 8, ImageLimits::new())).expect("decode");
    assert_eq!(back, transparent_rgb);
}

#[test]
fn spawn_failure_fails_and_wakes_all_concurrently_queued_futures() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Barrier, Mutex, OnceLock};

    struct CountingWaker(AtomicUsize);

    impl Wake for CountingWaker {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::AcqRel);
        }

        fn wake_by_ref(self: &Arc<Self>) {
            self.0.fetch_add(1, Ordering::AcqRel);
        }
    }

    static FAIL_POOL: Mutex<super::pool::TransformQueue> =
        Mutex::new(super::pool::TransformQueue::new());
    static ENTER_SPAWN: OnceLock<Barrier> = OnceLock::new();
    static RELEASE_SPAWN: OnceLock<Barrier> = OnceLock::new();
    static SPAWN_CALLS: AtomicUsize = AtomicUsize::new(0);

    fn slow_failing_spawn(
        _name: &'static str,
        _f: Box<dyn FnOnce() + Send>,
    ) -> std::io::Result<()> {
        SPAWN_CALLS.fetch_add(1, Ordering::AcqRel);
        ENTER_SPAWN.get().unwrap().wait();
        RELEASE_SPAWN.get().unwrap().wait();
        Err(std::io::Error::other("simulated EAGAIN"))
    }

    let enter = ENTER_SPAWN.get_or_init(|| Barrier::new(2));
    let release = RELEASE_SPAWN.get_or_init(|| Barrier::new(2));

    let t1 = thread::spawn(|| {
        block_on(super::pool::run_in_with_spawner(
            &FAIL_POOL,
            1,
            slow_failing_spawn,
            |_| Ok(1usize),
        ))
    });
    enter.wait();

    let wakes = Arc::new(CountingWaker(AtomicUsize::new(0)));
    let waker = Waker::from(Arc::clone(&wakes));
    let mut cx = Context::from_waker(&waker);
    let mut f2 = Box::pin(super::pool::run_in_with_spawner(
        &FAIL_POOL,
        1,
        slow_failing_spawn,
        |_| Ok(2usize),
    ));
    let mut f3 = Box::pin(super::pool::run_in_with_spawner(
        &FAIL_POOL,
        1,
        slow_failing_spawn,
        |_| Ok(3usize),
    ));
    assert!(matches!(f2.as_mut().poll(&mut cx), Poll::Pending));
    assert!(matches!(f3.as_mut().poll(&mut cx), Poll::Pending));

    release.wait();

    let r1 = t1.join().expect("spawner thread finished");
    assert!(r1.unwrap_err().0.contains("simulated EAGAIN"));
    assert_eq!(wakes.0.load(Ordering::Acquire), 2);
    assert!(matches!(
        f2.as_mut().poll(&mut cx),
        Poll::Ready(Err(ref e)) if e.0.contains("simulated EAGAIN")
    ));
    assert!(matches!(
        f3.as_mut().poll(&mut cx),
        Poll::Ready(Err(ref e)) if e.0.contains("simulated EAGAIN")
    ));
    assert_eq!(SPAWN_CALLS.load(Ordering::Acquire), 1);

    // Queue remains usable once a working spawner runs again.
    let recovered = block_on(super::pool::run_in(&FAIL_POOL, 1, |_| Ok(99usize))).unwrap();
    assert_eq!(recovered, 99);
}
