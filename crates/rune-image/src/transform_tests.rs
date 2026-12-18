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
            (got_w, got_h, got_rgba),
            (exp_w, exp_h, exp_rgba),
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
