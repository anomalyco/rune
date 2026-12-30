use std::sync::Arc;

use crate::{ImageCache, ImageLimits, header, mips, scaled};

/// Encodes a solid-color or two-band RGB8 PNG quickly (fast deflate, no filter) so even >8192 px
/// images encode in milliseconds inside unit tests.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn encode_banded_rgb_png(w: u32, h: u32, top: [u8; 3], bottom: [u8; 3]) -> Vec<u8> {
    let top_row: Vec<u8> = top.repeat(w as usize);
    let bot_row: Vec<u8> = bottom.repeat(w as usize);
    let half = h / 2;
    let mut raw = Vec::with_capacity(w as usize * h as usize * 3);
    for y in 0..h {
        raw.extend_from_slice(if y < half { &top_row } else { &bot_row });
    }
    let opts = rune_codecs::png::EncodeOptions {
        compression: 1,
        filter: rune_codecs::png::FilterStrategy::None,
        ..rune_codecs::png::EncodeOptions::default()
    };
    rune_codecs::png::encode_rgb8_with_options(w, h, &raw, &opts).expect("png encode")
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn encode_solid_rgb_jpeg(w: u32, h: u32, color: [u8; 3]) -> Vec<u8> {
    let mut raw = Vec::with_capacity(w as usize * h as usize * 3);
    let row: Vec<u8> = color.repeat(w as usize);
    for _ in 0..h {
        raw.extend_from_slice(&row);
    }
    crate::test_fixtures::encode_jpeg_rgb(w, h, &raw, 85, None)
}

/// Inserts a minimal EXIF APP1 segment with a single Orientation tag (`orient` in 1..=8) right
/// after JPEG's SOI marker (`0xFF 0xD8`).
fn inject_jpeg_exif_orientation(jpeg: &[u8], orient: u16) -> Vec<u8> {
    assert!(jpeg.starts_with(&[0xff, 0xd8]));
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"II");
    tiff.extend_from_slice(&42u16.to_le_bytes());
    tiff.extend_from_slice(&8u32.to_le_bytes());
    tiff.extend_from_slice(&1u16.to_le_bytes()); // 1 IFD0 entry
    tiff.extend_from_slice(&0x0112u16.to_le_bytes()); // Orientation tag
    tiff.extend_from_slice(&3u16.to_le_bytes()); // SHORT
    tiff.extend_from_slice(&1u32.to_le_bytes()); // count = 1
    tiff.extend_from_slice(&orient.to_le_bytes());
    tiff.extend_from_slice(&0u16.to_le_bytes());
    tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD = 0

    let mut payload = b"Exif\0\0".to_vec();
    payload.extend_from_slice(&tiff);
    let seg_len = (payload.len() + 2) as u16;
    let mut out = Vec::with_capacity(jpeg.len() + payload.len() + 4);
    out.extend_from_slice(&jpeg[..2]);
    out.extend_from_slice(&[0xff, 0xe1]);
    out.extend_from_slice(&seg_len.to_be_bytes());
    out.extend_from_slice(&payload);
    out.extend_from_slice(&jpeg[2..]);
    out
}

/// Inserts a valid PNG `eXIf` chunk with Orientation `orient` immediately after `IHDR`.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn inject_png_exif_orientation(png_bytes: &[u8], orient: u16) -> Vec<u8> {
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"MM");
    tiff.extend_from_slice(&42u16.to_be_bytes());
    tiff.extend_from_slice(&8u32.to_be_bytes());
    tiff.extend_from_slice(&1u16.to_be_bytes());
    tiff.extend_from_slice(&0x0112u16.to_be_bytes());
    tiff.extend_from_slice(&3u16.to_be_bytes());
    tiff.extend_from_slice(&1u32.to_be_bytes());
    tiff.extend_from_slice(&orient.to_be_bytes());
    tiff.extend_from_slice(&0u16.to_be_bytes());
    tiff.extend_from_slice(&0u32.to_be_bytes());

    let mut crc_input = b"eXIf".to_vec();
    crc_input.extend_from_slice(&tiff);
    let crc = crc32_ieee(&crc_input);

    // PNG signature (8) + IHDR chunk (4 len + 4 type + 13 data + 4 crc = 25) = 33 bytes.
    let split = 33;
    let mut out = Vec::with_capacity(png_bytes.len() + 12 + tiff.len());
    out.extend_from_slice(&png_bytes[..split]);
    out.extend_from_slice(&(tiff.len() as u32).to_be_bytes());
    out.extend_from_slice(b"eXIf");
    out.extend_from_slice(&tiff);
    out.extend_from_slice(&crc.to_be_bytes());
    out.extend_from_slice(&png_bytes[split..]);
    out
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
#[test]
fn row_downsampler_matches_full_buffer_area_filter_for_rgb_and_rgba() {
    // Non-power-of-two odd dimensions with translucent pixels and color gradients.
    let (w, h, nw, nh) = (37u32, 23u32, 11u32, 7u32);
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            let r = ((x * 7 + y * 3) % 256) as u8;
            let g = ((x * 11 + y * 13) % 256) as u8;
            let b = ((x * 5 + y * 17) % 256) as u8;
            let a = if (x + y) % 5 == 0 { 0 } else { ((x * 19 + y * 23) % 256) as u8 };
            rgba.extend_from_slice(&[r, g, b, a]);
            rgb.extend_from_slice(&[r, g, b]);
        }
    }

    let (_, _, expected_rgba) = mips::downsample_rgba_to(w, h, rgba.clone(), nw, nh).unwrap();
    let mut ds_rgba = scaled::RowDownsampler::new(w, h, nw, nh, false).unwrap();
    for y in 0..h as usize {
        ds_rgba.push_rgba_row(&rgba[y * w as usize * 4..(y + 1) * w as usize * 4]).unwrap();
    }
    let (rw, rh, got_rgba) = ds_rgba.finish().unwrap();
    assert_eq!((rw, rh), (nw, nh));
    assert_eq!(got_rgba, expected_rgba, "RowDownsampler RGBA must match downsample_rgba_to exactly");

    let (_, _, expected_rgb) = mips::downsample_rgb_to_rgba(w, h, &rgb, nw, nh).unwrap();
    let mut ds_rgb = scaled::RowDownsampler::new(w, h, nw, nh, true).unwrap();
    for y in 0..h as usize {
        ds_rgb.push_rgb_row(&rgb[y * w as usize * 3..(y + 1) * w as usize * 3]).unwrap();
    }
    let (rw, rh, got_rgb) = ds_rgb.finish().unwrap();
    assert_eq!((rw, rh), (nw, nh));
    assert_eq!(got_rgb, expected_rgb, "RowDownsampler RGB must match downsample_rgb_to_rgba exactly");
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn scaled_png_over_8192_rejects_by_default_and_streams_when_opted_in() {
    let png_bytes = encode_banded_rgb_png(9000, 64, [240, 20, 20], [20, 40, 240]);
    let cache = ImageCache::new(Arc::new(|| {}));

    // Default scaled load keeps the 8192 px ceiling for untrusted inputs.
    assert!(cache.load_scaled(png_bytes.clone(), 450.0, 1.0).wait().is_err());
    assert!(cache.load_scaled_with_limits(png_bytes.clone(), 450.0, 1.0, ImageLimits::new()).wait().is_err());

    // Unscaled load STILL rejects >8192 even when source limits are raised.
    let raised = ImageLimits::new().with_max_source_side(16_384);
    assert!(cache.load_with_limits(png_bytes.clone(), raised).wait().is_err());

    // Scaled load with opted-in source side streams and downscales cleanly.
    let img = cache.load_scaled_with_limits(png_bytes.clone(), 450.0, 1.0, raised);
    assert_eq!(img.wait(), Ok([450, 3]));
    let decoded = img.decoded().unwrap().unwrap();
    let top_px = &decoded.mips[0].pixels[0..4];
    let bot_row = 2 * 450 * 4;
    let bot_px = &decoded.mips[0].pixels[bot_row..bot_row + 4];
    assert_eq!(top_px, &[240, 20, 20, 255]);
    assert_eq!(bot_px, &[20, 40, 240, 255]);

    // Output limits still apply even when source limits are raised.
    let tight_out = ImageLimits::new().with_max_side(100).with_max_source_side(16_384);
    assert!(cache.load_scaled_with_limits(png_bytes.clone(), 200.0, 1.0, tight_out).wait().is_err());
    assert_eq!(cache.load_scaled_with_limits(png_bytes, 100.0, 1.0, tight_out).wait(), Ok([100, 1]));
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn scaled_png_over_256_mib_rgba_streams_inside_default_alloc_cap() {
    // Verify ImageLimits::default() enforces the 256 MiB MAX_ALLOC cap on 72 MP (9000 x 8000) RGBA
    // while allowing opted-in source dimensions for row-streamed decode.
    let defaults = ImageLimits::default();
    assert_eq!(defaults.max_alloc(), crate::MAX_ALLOC);
    assert_eq!(defaults.max_source_alloc(), crate::MAX_ALLOC);
    assert!(!defaults.fits(9000, 8000, 4));
    let default_raised = defaults.with_max_source_side(16_384).with_max_source_pixels(80_000_000);
    assert!(default_raised.source_fits_dimensions(9000, 8000));
    assert!(!default_raised.source_fits_alloc(9000, 8000, 4));

    // 1024 x 1024 = 1 MP (4 MiB as RGBA8, 3 MiB as RGB8 — both exceed the 2 MiB alloc cap).
    let png_bytes = encode_banded_rgb_png(1024, 1024, [10, 200, 30], [10, 200, 30]);
    let cache = ImageCache::new(Arc::new(|| {}));
    let base = ImageLimits::new()
        .with_max_side(512)
        .with_max_pixels(512 * 512)
        .with_max_alloc(2 << 20);

    // Raising only max_source_side still enforces the base source pixel budget.
    let side_only = base.with_max_source_side(2_048);
    assert!(cache.load_scaled_with_limits(png_bytes.clone(), 256.0, 1.0, side_only).wait().is_err());

    // Raising source side + source pixels streams rows inside the 2 MiB max_source_alloc cap.
    let raised = base
        .with_max_source_side(2_048)
        .with_max_source_pixels(2_000_000)
        .with_max_source_alloc(2 << 20);
    assert_eq!(raised.max_source_alloc(), 2 << 20);
    let img = cache.load_scaled_with_limits(png_bytes, 256.0, 1.0, raised);
    assert_eq!(img.wait(), Ok([256, 256]));
    let px = &img.decoded().unwrap().unwrap().mips[0].pixels[0..4];
    assert_eq!(px, &[10, 200, 30, 255]);
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn scaled_jpeg_over_source_limits_decodes_rgb8_downscale_and_exif() {
    let cache = ImageCache::new(Arc::new(|| {}));
    // Verify ImageLimits::default() enforces MAX_ALLOC (256 MiB) on 69.12 MP RGBA (276 MiB > 256 MiB)
    // while allowing full 3-byte RGB8 decode + downscale (207 MiB <= 256 MiB), and refuses >8192 px end-to-end.
    let default_raised = ImageLimits::default()
        .with_max_source_side(16_384)
        .with_max_source_pixels(80_000_000);
    assert!(!default_raised.source_fits_alloc(9600, 7200, 4));
    assert!(default_raised.source_fits_alloc(9600, 7200, 3));
    let over_8192 = encode_solid_rgb_jpeg(9000, 16, [40, 160, 220]);
    assert!(cache.load_scaled(over_8192, 400.0, 1.0).wait().is_err());

    // 1600 x 1200 = 1.92 MP (7.68 MiB as RGBA8 > 6 MiB cap, 5.76 MiB as RGB8 <= 6 MiB cap),
    // exercising full RGB8 decode + 4x downscale (1600 x 1200 -> 400 x 300) under max_source_alloc / max_source_side.
    let jpeg = encode_solid_rgb_jpeg(1600, 1200, [40, 160, 220]);
    let base = ImageLimits::new()
        .with_max_side(512)
        .with_max_pixels(512 * 512)
        .with_max_alloc(6 << 20);
    assert!(cache.load_scaled_with_limits(jpeg.clone(), 400.0, 1.0, base).wait().is_err());

    let raised = base
        .with_max_source_side(2_048)
        .with_max_source_pixels(2_000_000)
        .with_max_source_alloc(6 << 20);
    let img = cache.load_scaled_with_limits(jpeg, 400.0, 1.0, raised);
    assert_eq!(img.wait(), Ok([400, 300]));
    let px = &img.decoded().unwrap().unwrap().mips[0].pixels[0..4];
    assert!((i16::from(px[0]) - 40).abs() <= 4 && (i16::from(px[1]) - 160).abs() <= 4 && (i16::from(px[2]) - 220).abs() <= 4);
    assert_eq!(px[3], 255);

    // EXIF Rotate90 swaps dimensions on scaled JPEG (1024 x 128 -> upright 128 x 1024 -> 32 x 256).
    let wide = encode_solid_rgb_jpeg(1024, 128, [200, 100, 50]);
    let rotated = inject_jpeg_exif_orientation(&wide, 6);
    let img_rot = cache.load_scaled_with_limits(rotated, 256.0, 1.0, base.with_max_source_side(2_048));
    assert_eq!(img_rot.wait(), Ok([32, 256]));
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn scaled_png_handles_exif_grayscale_alpha_and_interlaced_source_alloc_fallback() {
    let cache = ImageCache::new(Arc::new(|| {}));

    // 1. Pre-IDAT PNG eXIf Rotate90 swaps dimensions (128 x 64 -> upright 64 x 128 -> 16 x 32).
    let base_png = encode_banded_rgb_png(128, 64, [255, 0, 0], [0, 0, 255]);
    let exif_png = inject_png_exif_orientation(&base_png, 6);
    let img = cache.load_scaled(exif_png, 32.0, 1.0);
    assert_eq!(img.wait(), Ok([16, 32]));

    // 2. GrayscaleAlpha PNG row-streaming preserves alpha.
    let ga_png = rune_codecs::png::encode_raw(
        32,
        32,
        rune_codecs::png::ColorType::GrayscaleAlpha,
        rune_codecs::png::BitDepth::Eight,
        &[180u8, 128].repeat(32 * 32),
        None,
        None,
        &rune_codecs::png::EncodeOptions::default(),
    )
    .unwrap();
    let ga = cache.load_scaled(ga_png, 8.0, 1.0);
    assert_eq!(ga.wait(), Ok([8, 8]));
    let px = &ga.decoded().unwrap().unwrap().mips[0].pixels[0..4];
    assert_eq!(px[3], 128);

    // 3. Non-streaming format (BMP) respects with_max_source_alloc fallback!
    let bmp = crate::test_fixtures::encode_bmp_rgba(64, 64, &[10u8, 20, 30, 255].repeat(64 * 64));
    // 64x64 RGBA = 16384 bytes; output 8x8 RGBA = 256 bytes.
    let too_tight = ImageLimits::new().with_max_alloc(4096);
    assert!(cache.load_scaled_with_limits(bmp.clone(), 8.0, 1.0, too_tight).wait().is_err());
    let raised_alloc = too_tight.with_max_source_alloc(64 * 1024);
    assert_eq!(cache.load_scaled_with_limits(bmp, 8.0, 1.0, raised_alloc).wait(), Ok([8, 8]));
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn file_scaled_and_file_scaled_with_limits_scale_rasters_isolate_cache_and_preserve_svg() {
    let dir = std::env::temp_dir().join(format!(
        "rune-image-file-scaled-{}",
        rune_core::time::system_now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();

    let small_path = dir.join("small.png");
    let small_png = crate::test_fixtures::encode_png_solid(128, 64, [50, 100, 150, 255]);
    std::fs::write(&small_path, &small_png).unwrap();

    let wide_path = dir.join("wide.png");
    std::fs::write(&wide_path, encode_banded_rgb_png(9000, 64, [20, 200, 40], [20, 200, 40])).unwrap();

    let cache = ImageCache::new(Arc::new(|| {}));

    // file() keeps full raster resolution; file_scaled() scales down to target box.
    assert_eq!(cache.file(&small_path, 32.0, 1.0).wait(), Ok([128, 64]));
    let fs_default = cache.file_scaled(&small_path, 32.0, 1.0);
    let fs_explicit_default = cache.file_scaled_with_limits(&small_path, 32.0, 1.0, ImageLimits::default());
    assert_eq!(fs_default.id(), fs_explicit_default.id(), "default limits share cache key with file_scaled");
    assert_eq!(fs_default.wait(), Ok([32, 16]));

    // >8192 px local file fails under default file_scaled and succeeds with raised source side
    // without cache poisoning.
    assert!(cache.file_scaled(&wide_path, 450.0, 1.0).wait().is_err());
    let wide_ok = cache.file_scaled_with_limits(
        &wide_path,
        450.0,
        1.0,
        ImageLimits::new().with_max_source_side(16_384),
    );
    assert_eq!(wide_ok.wait(), Ok([450, 3]));

    // Missing file sets is_not_found().
    let missing = cache.file_scaled(dir.join("missing.png"), 32.0, 1.0);
    assert!(missing.wait().is_err());
    assert!(missing.is_not_found());

    // SVG file rasterizes to target pixel size and preserves intrinsic size.
    #[cfg(feature = "svg")]
    {
        let svg_path = dir.join("icon.svg");
        std::fs::write(
            &svg_path,
            br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="20" height="10" fill="#000"/></svg>"##,
        )
        .unwrap();
        let svg_img = cache.file_scaled(&svg_path, 32.0, 2.0);
        assert_eq!(svg_img.wait(), Ok([64, 32]));
        assert_eq!(svg_img.intrinsic_size(), Some([20.0, 10.0]));
    }

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn web_scaled_preflight_and_resize_target_respect_source_and_output_limits() {
    // Construct a minimal 9000 x 6000 JPEG header (SOI + SOF0 + EOI).
    let mut jpeg = vec![0xff, 0xd8, 0xff, 0xc0, 0x00, 0x0b, 8];
    jpeg.extend_from_slice(&6000u16.to_be_bytes());
    jpeg.extend_from_slice(&9000u16.to_be_bytes());
    jpeg.extend_from_slice(&[1, 1, 0x11, 0, 0xff, 0xd9]);

    // Default preflight rejects 9000 x 6000.
    assert!(header::check_with_limits(&jpeg, ImageLimits::new().for_web_scaled_preflight()).is_err());

    // Opt-in source side allows preflight and yields exact 1600 x 1067 resize target.
    let raised = ImageLimits::new().with_max_source_side(16_384);
    assert!(header::check_with_limits(&jpeg, raised.for_web_scaled_preflight()).is_ok());
    assert_eq!(scaled::web_resize_target(&jpeg, 1600, raised), Ok(Some((1600, 1067))));

    // EXIF Rotate90 swaps upright resize target to 1067 x 1600 so createImageBitmap never stretches.
    let rotated = inject_jpeg_exif_orientation(&jpeg, 6);
    assert_eq!(scaled::web_resize_target(&rotated, 1600, raised), Ok(Some((1067, 1600))));

    // Tight output limit rejects target exceeding max_side.
    let tight_out = raised.with_max_side(512);
    assert!(scaled::web_resize_target(&jpeg, 1600, tight_out).is_err());
    assert_eq!(scaled::web_resize_target(&jpeg, 512, tight_out), Ok(Some((512, 341))));
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn load_resized_jpeg_respects_exif_orientation_and_preserves_upright_intrinsic_size() {
    use crate::SurfaceFit;

    // 400x200 sensor JPEG with EXIF Rotate90 -> upright dimensions are 200x400.
    let base_jpg = encode_solid_rgb_jpeg(400, 200, [40, 120, 200]);
    let rotated_jpg = inject_jpeg_exif_orientation(&base_jpg, 6);
    let cache = ImageCache::new(Arc::new(|| {}));

    // Fit into 100x100 pt @ 1x -> upright 50x100, intrinsic stays upright 200x400.
    let fit = cache.load_resized(rotated_jpg.clone(), [100.0, 100.0], 1.0, SurfaceFit::Fit);
    assert_eq!(fit.wait(), Ok([50, 100]));
    assert_eq!(fit.intrinsic_size(), Some([200.0, 400.0]));

    // Fill a 100x80 pt @ 1x card -> upright 100x200 (covers width=100 at 1:1), intrinsic 200x400.
    let fill = cache.load_resized(rotated_jpg, [100.0, 80.0], 1.0, SurfaceFit::Fill);
    assert_eq!(fill.wait(), Ok([100, 200]));
    assert_eq!(fill.intrinsic_size(), Some([200.0, 400.0]));
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "icc"))]
#[test]
fn linear_rgb_icc_converts_before_downsampling_on_png_and_jpeg() {
    let linear_icc = crate::test_fixtures::icc_linear_srgb();

    // 8x8 black/white 2x2 checkerboard (0 or 255 in linear RGB => also 0 or 255 in sRGB).
    // Averaged in linear light: 0.5 -> sRGB ~188 (deferring Linear->sRGB ICC after sRGB
    // resampling would wrongly re-apply the sRGB curve to 188 and yield ~223).
    let mut rgb = Vec::with_capacity(8 * 8 * 3);
    for y in 0..8u32 {
        for x in 0..8u32 {
            let v = if ((x / 2) + (y / 2)) % 2 == 0 { 0u8 } else { 255u8 };
            rgb.extend_from_slice(&[v, v, v]);
        }
    }

    // PNG with Linear RGB iCCP chunk downscaled 4x -> 2x2.
    let png_bytes = crate::test_fixtures::encode_png_rgb(8, 8, &rgb, Some(&linear_icc));
    let cache = ImageCache::new(Arc::new(|| {}));
    let png_scaled = cache.load_scaled(png_bytes, 2.0, 1.0);
    assert_eq!(png_scaled.wait(), Ok([2, 2]));
    let png_px = png_scaled.to_rgba().unwrap().2;
    for p in png_px.as_chunks::<4>().0 {
        assert!(
            p[0].abs_diff(188) <= 3 && p[1].abs_diff(188) <= 3 && p[2].abs_diff(188) <= 3,
            "Linear-RGB PNG downscale must average to sRGB ~188 (not ~223): {p:?}",
        );
    }

    // JPEG with Linear RGB APP2 ICC downscaled 4x -> 2x2.
    let jpg_bytes = crate::test_fixtures::encode_jpeg_rgb(8, 8, &rgb, 100, Some(&linear_icc));
    let jpg_scaled = cache.load_scaled(jpg_bytes, 2.0, 1.0);
    assert_eq!(jpg_scaled.wait(), Ok([2, 2]));
    let jpg_px = jpg_scaled.to_rgba().unwrap().2;
    for p in jpg_px.as_chunks::<4>().0 {
        assert!(
            p[0].abs_diff(188) <= 5 && p[1].abs_diff(188) <= 5 && p[2].abs_diff(188) <= 5,
            "Linear-RGB JPEG downscale must average to sRGB ~188 (not ~223): {p:?}",
        );
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn gradient_rgb(w: u32, h: u32) -> Vec<u8> {
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            rgb.push(((x * 13 + y * 7) % 256) as u8);
            rgb.push(((x * 5 + y * 19 + 40) % 256) as u8);
            rgb.push(((x * 11 + y * 3 + 90) % 256) as u8);
        }
    }
    rgb
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn downsample_rgb_via_rows(w: u32, h: u32, rgb: &[u8], tw: u32, th: u32) -> Vec<u8> {
    let mut ds = scaled::RowDownsampler::new(w, h, tw, th, true).expect("downsampler");
    let stride = w as usize * 3;
    for y in 0..h as usize {
        ds.push_rgb_row(&rgb[y * stride..(y + 1) * stride]).expect("push row");
    }
    ds.finish().expect("finish").2
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn streamed_jpeg_downscale_parity_unscaled_and_mid_row_cancellation() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (w, h) = (37u32, 23u32);
    let jpg = crate::test_fixtures::encode_jpeg_rgb(w, h, &gradient_rgb(w, h), 92, None);
    let lim = ImageLimits::new();
    let jlim = rune_jpeg::DecodeLimits::default();

    let jopts = rune_jpeg::DecodeOptions::new(jlim);
    // Sub-2x downscale (37x23 -> 25x16) stays at 1/1 IDCT and matches full decode + RowDownsampler.
    let ref_rgb = rune_jpeg::decode_rgb8(&jpg, jlim).expect("ref rgb8").pixels;
    let expected_sub2 = downsample_rgb_via_rows(w, h, &ref_rgb, 25, 16);
    let (_, _, expected_area_sub2) =
        mips::downsample_rgb_to_rgba(w, h, &ref_rgb, 25, 16).expect("area");
    assert_eq!(expected_sub2, expected_area_sub2);
    let got_sub2 = crate::decode::jpeg::decode_jpeg_alive(
        &jpg,
        lim,
        Some(mips::ResizeTarget::max_square(25)),
        &|| true,
    )
    .expect("alive")
    .expect("sub-2x scaled decode");
    assert_eq!((got_sub2.width, got_sub2.height), (25, 16));
    assert_eq!(got_sub2.rgba, expected_sub2);

    // Non-dyadic odd >= 2x downscale (37x23 -> 11x7) uses 1/2 IDCT (19x12) + RowDownsampler.
    let half = rune_jpeg::decode_rgb8_scaled(&jpg, jopts, rune_jpeg::IdctScale::Half)
        .expect("half rgb8");
    assert_eq!((half.info.width, half.info.height), (19, 12));
    let expected_scaled = downsample_rgb_via_rows(19, 12, &half.pixels, 11, 7);
    let target = mips::ResizeTarget::max_square(11);
    let got = crate::decode::jpeg::decode_jpeg_alive(&jpg, lim, Some(target), &|| true)
        .expect("alive")
        .expect("scaled decode");
    assert_eq!((got.width, got.height), (11, 7));
    assert_eq!(got.rgba, expected_scaled);

    // EXIF Rotate90 applies to the downscaled buffer (11x7 -> 7x11).
    let rotated = inject_jpeg_exif_orientation(&jpg, 6);
    let expected_rot = scaled::apply_orientation_rgba(
        11,
        7,
        expected_scaled,
        crate::decode::orient::Orientation::Rotate90,
    )
    .expect("rotate expected");
    let got_rot = crate::decode::jpeg::decode_jpeg_alive(&rotated, lim, Some(target), &|| true)
        .expect("alive")
        .expect("rotated scaled decode");
    assert_eq!((got_rot.width, got_rot.height), (expected_rot.0, expected_rot.1));
    assert_eq!(got_rot.rgba, expected_rot.2);

    // 1:1 unscaled path matches decode_rgba8 byte-for-byte.
    let ref_rgba = rune_jpeg::decode_rgba8(&jpg, jlim).expect("ref rgba8").pixels;
    let full = crate::decode::jpeg::decode_jpeg_alive(&jpg, lim, None, &|| true)
        .expect("alive")
        .expect("full decode");
    assert_eq!((full.width, full.height), (w, h));
    assert_eq!(full.rgba, ref_rgba);

    // Mid-decode cancellation inside the 64-row streaming callback (13x192 -> 1/2 IDCT 7x96;
    // checks: entry, pre-decode, row 0, row 64).
    let tall = crate::test_fixtures::encode_jpeg_rgb(13, 192, &gradient_rgb(13, 192), 85, None);
    let checks = AtomicUsize::new(0);
    let cancelled = crate::decode::jpeg::decode_jpeg_alive(
        &tall,
        lim,
        Some(mips::ResizeTarget::max_square(64)),
        &|| checks.fetch_add(1, Ordering::SeqCst) < 3,
    );
    assert!(cancelled.is_none(), "expected cancellation at row 64");
    assert_eq!(checks.load(Ordering::SeqCst), 4);
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "icc"))]
#[test]
fn streamed_jpeg_downscale_matches_full_icc_conversion_and_preserves_display_p3() {
    let (w, h) = (37u32, 23u32);
    let src = gradient_rgb(w, h);
    let lim = ImageLimits::new();
    let jopts = rune_jpeg::DecodeOptions::new(rune_jpeg::DecodeLimits::default());
    let target = mips::ResizeTarget::max_square(11);

    let adobe = crate::test_fixtures::icc_adobe_rgb();
    let adobe_jpg = crate::test_fixtures::encode_jpeg_rgb(w, h, &src, 92, Some(&adobe));
    let mut ref_adobe =
        rune_jpeg::decode_rgb8_scaled(&adobe_jpg, jopts, rune_jpeg::IdctScale::Half)
            .expect("ref adobe");
    let ref_gamut = crate::icc::apply_rgb(Some(&adobe), None, &mut ref_adobe.pixels);
    let expected_adobe =
        downsample_rgb_via_rows(ref_adobe.info.width, ref_adobe.info.height, &ref_adobe.pixels, 11, 7);
    let got_adobe = crate::decode::jpeg::decode_jpeg_alive(&adobe_jpg, lim, Some(target), &|| true)
        .expect("alive")
        .expect("adobe scaled");
    assert_eq!(ref_gamut, crate::ColorGamut::Srgb);
    assert_eq!(got_adobe.gamut, crate::ColorGamut::Srgb);
    assert_eq!(got_adobe.rgba, expected_adobe);

    let p3 = crate::test_fixtures::icc_display_p3();
    let p3_jpg = crate::test_fixtures::encode_jpeg_rgb(w, h, &src, 92, Some(&p3));
    let ref_p3 = rune_jpeg::decode_rgb8_scaled(&p3_jpg, jopts, rune_jpeg::IdctScale::Half)
        .expect("ref p3");
    let expected_p3 =
        downsample_rgb_via_rows(ref_p3.info.width, ref_p3.info.height, &ref_p3.pixels, 11, 7);
    let got_p3 = crate::decode::jpeg::decode_jpeg_alive(&p3_jpg, lim, Some(target), &|| true)
        .expect("alive")
        .expect("p3 scaled");
    assert_eq!(got_p3.gamut, crate::ColorGamut::DisplayP3);
    assert_eq!(got_p3.rgba, expected_p3);
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn streamed_jpeg_downscale_dyadic_and_extreme_ratio_parity() {
    let lim = ImageLimits::new();
    let jlim = rune_jpeg::DecodeLimits::default();
    let jopts = rune_jpeg::DecodeOptions::new(jlim);

    for (w, h, dst) in [(2u32, 2u32, 1u32), (4, 4, 1), (32, 32, 16), (256, 256, 1)] {
        let jpg = crate::test_fixtures::encode_jpeg_rgb(w, h, &gradient_rgb(w, h), 92, None);
        let ref_rgb = rune_jpeg::decode_rgb8(&jpg, jlim).expect("ref rgb8").pixels;
        let expected_row = downsample_rgb_via_rows(w, h, &ref_rgb, dst, dst);
        let (_, _, expected_area) =
            mips::downsample_rgb_to_rgba(w, h, &ref_rgb, dst, dst).expect("area");
        let row_diff = expected_row
            .iter()
            .zip(&expected_area)
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap_or(0);
        assert!(row_diff <= 1, "{w}x{h}->{dst}x{dst}: RowDownsampler max LSB diff {row_diff} > 1");

        let scale = rune_jpeg::IdctScale::for_target(w, h, dst, dst);
        let scaled_ref = rune_jpeg::decode_rgb8_scaled(&jpg, jopts, scale).expect("scaled ref");
        let expected_got = if (scaled_ref.info.width, scaled_ref.info.height) == (dst, dst) {
            scaled_ref
                .pixels
                .as_chunks::<3>()
                .0
                .iter()
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect()
        } else {
            downsample_rgb_via_rows(
                scaled_ref.info.width,
                scaled_ref.info.height,
                &scaled_ref.pixels,
                dst,
                dst,
            )
        };
        let target = mips::ResizeTarget::max_square(dst);
        let got = crate::decode::jpeg::decode_jpeg_alive(&jpg, lim, Some(target), &|| true)
            .expect("alive")
            .expect("dyadic decode");
        assert_eq!((got.width, got.height), (dst, dst));
        assert_eq!(got.rgba, expected_got, "{w}x{h}->{dst}x{dst} must match scaled IDCT + sink");
        assert!(got.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
    }

    // Pin accepted ±1 LSB dyadic rounding delta (2D linear halving vs separable H+V).
    let quad = [0u8, 0, 0, 6, 6, 6, 6, 6, 6, 6, 6, 6];
    let (_, _, dyad_px) = mips::downsample_rgb_to_rgba(2, 2, &quad, 1, 1).expect("dyad 2x2");
    assert_eq!(dyad_px, vec![4, 4, 4, 255]);
    assert_eq!(downsample_rgb_via_rows(2, 2, &quad, 1, 1), vec![5, 5, 5, 255]);

    // Extreme ratio (> MAX_FIXED_POINT_RATIO = 16,384): exercises f64 reference without overflow.
    let wide_w = 16_385u32;
    let mut wide = Vec::with_capacity(wide_w as usize * 3);
    for x in 0..wide_w {
        let v = if x % 3 == 1 { 255u8 } else { 0u8 };
        wide.extend_from_slice(&[v, 255 - v, if x % 2 == 0 { 180 } else { 20 }]);
    }
    let wide_jpg = crate::test_fixtures::encode_jpeg_rgb(wide_w, 1, &wide, 92, None);
    let wide_jlim =
        rune_jpeg::DecodeLimits::new(wide_w, 1, u64::from(wide_w), wide_w as usize * 4);
    let wide_ref = rune_jpeg::decode_rgb8(&wide_jpg, wide_jlim).expect("wide ref").pixels;
    let wide_row = downsample_rgb_via_rows(wide_w, 1, &wide_ref, 1, 1);
    let (_, _, wide_f64) = mips::downsample_rgb_to_rgba_with_max_source_alive(
        wide_w,
        1,
        &wide_ref,
        1,
        1,
        wide_w,
        &|| true,
    )
    .expect("alive")
    .expect("wide f64");
    let wide_got = crate::decode::jpeg::decode_jpeg_alive(
        &wide_jpg,
        lim.with_max_source_side(wide_w),
        Some(mips::ResizeTarget::max_square(1)),
        &|| true,
    )
    .expect("alive")
    .expect("wide decode");
    assert_eq!((wide_got.width, wide_got.height), (1, 1));
    assert_eq!(wide_got.rgba, wide_row);
    assert!(wide_got.rgba.iter().zip(&wide_f64).all(|(a, b)| a.abs_diff(*b) <= 1));
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn streamed_jpeg_reduced_idct_accuracy_and_exif_orientation() {
    let lim = ImageLimits::new();
    let jlim = rune_jpeg::DecodeLimits::default();
    for (w, h) in [(128u32, 96u32), (131, 99)] {
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                let r = (30 + (x * 180) / w) as u8;
                let g = (40 + (y * 170) / h) as u8;
                let b = (200 - ((x + y) * 140) / (w + h)) as u8;
                rgb.extend_from_slice(&[r, g, b]);
            }
        }
        let jpg = crate::test_fixtures::encode_jpeg_rgb(w, h, &rgb, 92, None);
        let full_rgb = rune_jpeg::decode_rgb8(&jpg, jlim).expect("full rgb").pixels;

        for max_px in [64u32, 32, 16] {
            let target = mips::ResizeTarget::max_square(max_px);
            let (tw, th) = target.dimensions(w, h);
            let ref_rgba = downsample_rgb_via_rows(w, h, &full_rgb, tw, th);
            let got = crate::decode::jpeg::decode_jpeg_alive(&jpg, lim, Some(target), &|| true)
                .expect("alive")
                .expect("reduced decode");
            assert_eq!((got.width, got.height), (tw, th));
            let max_err =
                got.rgba.iter().zip(&ref_rgba).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
            assert!(max_err <= 8, "{w}x{h}->{tw}x{th}: max_err={max_err}");
        }

        // EXIF Rotate90 (6) and Rotate270 (8) with non-square target and preserved intrinsic size.
        for (tag, orient) in [
            (6u16, crate::decode::orient::Orientation::Rotate90),
            (8u16, crate::decode::orient::Orientation::Rotate270),
        ] {
            let rot_jpg = inject_jpeg_exif_orientation(&jpg, tag);
            let target = mips::ResizeTarget {
                width: 12,
                height: 16,
                fit: crate::place::SurfaceFit::Fit,
                preserve_intrinsic: true,
            };
            let sensor = target.for_sensor_orientation(true);
            let (stw, sth) = sensor.dimensions(w, h);
            let got = crate::decode::jpeg::decode_jpeg_alive(&rot_jpg, lim, Some(target), &|| true)
                .expect("alive")
                .expect("rotated reduced decode");
            assert_eq!((got.width, got.height), (sth, stw));
            assert_eq!(got.intrinsic, Some([h as f32, w as f32]));

            let ref_sensor = downsample_rgb_via_rows(w, h, &full_rgb, stw, sth);
            let (_, _, ref_rot) =
                scaled::apply_orientation_rgba(stw, sth, ref_sensor, orient).expect("rotate ref");
            let max_err =
                got.rgba.iter().zip(&ref_rot).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
            assert!(max_err <= 8, "{w}x{h} tag={tag}: max_err={max_err}");
        }
    }
}

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
#[test]
fn row_downsampler_push_rgb_into_rgba_matches_expanded_rgba() {
    for (w, h, nw, nh) in [(37u32, 23u32, 11u32, 7u32), (15, 9, 4, 3), (8, 8, 2, 2), (1, 1, 1, 1)] {
        let mut ds_rgb = scaled::RowDownsampler::new(w, h, nw, nh, false).expect("rgba ds");
        let mut ds_ref = scaled::RowDownsampler::new(w, h, nw, nh, false).expect("ref ds");
        let mut ds_mix = scaled::RowDownsampler::new(w, h, nw, nh, false).expect("mix ds");
        let mut ds_mix_ref = scaled::RowDownsampler::new(w, h, nw, nh, false).expect("mix ref");
        for y in 0..h {
            let mut rgb = Vec::with_capacity(w as usize * 3);
            let mut rgba_op = Vec::with_capacity(w as usize * 4);
            let mut rgba_tr = Vec::with_capacity(w as usize * 4);
            for x in 0..w {
                let r = ((x * 7 + y * 13) % 256) as u8;
                let g = ((x * 11 + y * 5 + 31) % 256) as u8;
                let b = ((x * 19 + y * 3 + 97) % 256) as u8;
                let a = if (x + y) % 3 == 0 { 0 } else { ((x * 29 + y * 17) % 256) as u8 };
                rgb.extend_from_slice(&[r, g, b]);
                rgba_op.extend_from_slice(&[r, g, b, 255]);
                rgba_tr.extend_from_slice(&[r, g, b, a]);
            }
            ds_rgb.push_rgb_row(&rgb).expect("push rgb into rgba");
            ds_ref.push_rgba_row(&rgba_op).expect("push expanded rgba");
            if y % 2 == 0 {
                ds_mix.push_rgb_row(&rgb).expect("mix rgb");
                ds_mix_ref.push_rgba_row(&rgba_op).expect("mix ref op");
            } else {
                ds_mix.push_rgba_row(&rgba_tr).expect("mix rgba");
                ds_mix_ref.push_rgba_row(&rgba_tr).expect("mix ref tr");
            }
        }
        assert_eq!(ds_rgb.finish().expect("rgb"), ds_ref.finish().expect("ref"));
        assert_eq!(ds_mix.finish().expect("mix"), ds_mix_ref.finish().expect("mix ref"));
    }
}

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
#[test]
fn row_downsampler_skips_zero_weight_rows_and_preserves_flushing() {
    const S: u32 = 1 << 24;
    const H: u32 = S / 2;
    // 8 source rows -> 3 output rows covering leading (0), middle (2), trailing-flush (4),
    // unreferenced gap (5), shared active (6), and final-flush (7) zero-weight scanlines.
    let y_rows: &[(u32, &[u32])] = &[(0, &[0, H, 0, H, 0]), (6, &[S]), (6, &[S, 0])];
    let rgb_rows: [[u8; 3]; 8] = [
        [255, 0, 255],
        [240, 20, 40],
        [0, 255, 255],
        [20, 200, 120],
        [255, 255, 0],
        [128, 0, 255],
        [40, 80, 220],
        [255, 128, 0],
    ];
    let alphas: [u8; 8] = [0, 255, 128, 120, 64, 192, 200, 32];
    let make_rgb = |c: [u8; 3]| c.repeat(6);
    let make_rgba = |c: [u8; 3], a: u8| [c[0], c[1], c[2], a].repeat(6);

    let mut pair_op = make_rgba(rgb_rows[1], 255);
    pair_op.extend_from_slice(&make_rgba(rgb_rows[3], 255));
    let ref_row0_op = mips::downsample_rgba_to(6, 2, pair_op, 2, 1).expect("ref op 0").2;
    let ref_row1_op =
        mips::downsample_rgba_to(6, 1, make_rgba(rgb_rows[6], 255), 2, 1).expect("ref op 1").2;
    let mut pair_tr = make_rgba(rgb_rows[1], alphas[1]);
    pair_tr.extend_from_slice(&make_rgba(rgb_rows[3], alphas[3]));
    let ref_row0_tr = mips::downsample_rgba_to(6, 2, pair_tr, 2, 1).expect("ref tr 0").2;
    let ref_row1_tr =
        mips::downsample_rgba_to(6, 1, make_rgba(rgb_rows[6], alphas[6]), 2, 1).expect("ref tr 1").2;

    for opaque in [true, false] {
        let mut ds_rgb = scaled::RowDownsampler::new(6, 8, 2, 3, opaque).expect("ds rgb");
        ds_rgb.set_y_weights_for_test(mips::AxisWeights::from_rows_for_test(y_rows));
        let mut ds_rgba = scaled::RowDownsampler::new(6, 8, 2, 3, opaque).expect("ds rgba");
        ds_rgba.set_y_weights_for_test(mips::AxisWeights::from_rows_for_test(y_rows));
        for y in 0..8usize {
            let r = make_rgb(rgb_rows[y]);
            let ra = make_rgba(rgb_rows[y], alphas[y]);
            if y == 0 || y == 4 || y == 5 || y == 7 {
                assert!(ds_rgb.push_rgb_row(&r[..17]).is_err());
                assert!(ds_rgba.push_rgba_row(&ra[..23]).is_err());
            }
            ds_rgb.push_rgb_row(&r).expect("push rgb");
            ds_rgba.push_rgba_row(&ra).expect("push rgba");
        }
        assert!(ds_rgb.push_rgb_row(&make_rgb([0, 0, 0])).is_err());
        assert!(ds_rgba.push_rgba_row(&make_rgba([0, 0, 0], 255)).is_err());
        let (w1, h1, out_rgb) = ds_rgb.finish().expect("finish rgb");
        let (w2, h2, out_rgba) = ds_rgba.finish().expect("finish rgba");
        assert_eq!((w1, h1), (2, 3));
        assert_eq!((w2, h2), (2, 3));
        assert_eq!(&out_rgb[..8], ref_row0_op.as_slice());
        assert_eq!(&out_rgb[8..16], ref_row1_op.as_slice());
        assert_eq!(&out_rgb[16..24], ref_row1_op.as_slice());
        let (want0, want1) =
            if opaque { (&ref_row0_op, &ref_row1_op) } else { (&ref_row0_tr, &ref_row1_tr) };
        assert_eq!(&out_rgba[..8], want0.as_slice());
        assert_eq!(&out_rgba[8..16], want1.as_slice());
        assert_eq!(&out_rgba[16..24], want1.as_slice());
    }
}
