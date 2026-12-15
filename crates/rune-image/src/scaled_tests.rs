use std::io::Cursor;
use std::sync::Arc;

use crate::{ImageCache, ImageLimits, header, mips, scaled};

/// Encodes a solid-color or two-band RGB8 PNG quickly (fast deflate, no filter) so even >8192 px
/// images encode in milliseconds inside unit tests.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn encode_banded_rgb_png(w: u32, h: u32, top: [u8; 3], bottom: [u8; 3]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    enc.set_filter(png::Filter::NoFilter);
    let mut writer = enc.write_header().expect("png header");
    let mut stream = writer.stream_writer().expect("png stream");
    let top_row: Vec<u8> = top.repeat(w as usize);
    let bot_row: Vec<u8> = bottom.repeat(w as usize);
    let half = h / 2;
    use std::io::Write;
    for y in 0..h {
        stream.write_all(if y < half { &top_row } else { &bot_row }).expect("png row");
    }
    stream.finish().expect("png finish");
    drop(writer);
    out
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn encode_solid_rgb_jpeg(w: u32, h: u32, color: [u8; 3]) -> Vec<u8> {
    let mut raw = Vec::with_capacity(w as usize * h as usize * 3);
    let row: Vec<u8> = color.repeat(w as usize);
    for _ in 0..h {
        raw.extend_from_slice(&row);
    }
    let mut out = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85);
    enc.encode(&raw, w, h, image::ExtendedColorType::Rgb8).expect("jpeg encode");
    out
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
    let mut ga_png = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut ga_png, 32, 32);
        enc.set_color(png::ColorType::GrayscaleAlpha);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().unwrap();
        w.write_image_data(&[180u8, 128].repeat(32 * 32)).unwrap();
    }
    let ga = cache.load_scaled(ga_png, 8.0, 1.0);
    assert_eq!(ga.wait(), Ok([8, 8]));
    let px = &ga.decoded().unwrap().unwrap().mips[0].pixels[0..4];
    assert_eq!(px[3], 128);

    // 3. Non-streaming format (BMP) respects with_max_source_alloc fallback!
    let mut bmp = Vec::new();
    image::RgbaImage::from_pixel(64, 64, image::Rgba([10, 20, 30, 255]))
        .write_to(&mut Cursor::new(&mut bmp), image::ImageFormat::Bmp)
        .unwrap();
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
    let mut small_png = Vec::new();
    image::RgbaImage::from_pixel(128, 64, image::Rgba([50, 100, 150, 255]))
        .write_to(&mut Cursor::new(&mut small_png), image::ImageFormat::Png)
        .unwrap();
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
    use image::ImageEncoder;

    let linear_icc = moxcms::ColorProfile::new_from_cicp(moxcms::CicpProfile {
        color_primaries: moxcms::CicpColorPrimaries::Bt709,
        transfer_characteristics: moxcms::TransferCharacteristics::Linear,
        matrix_coefficients: moxcms::MatrixCoefficients::Identity,
        full_range: true,
    })
    .encode()
    .expect("encode linear RGB ICC profile");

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
    let mut png_bytes = Vec::new();
    {
        let mut enc = image::codecs::png::PngEncoder::new(&mut png_bytes);
        enc.set_icc_profile(linear_icc.clone()).unwrap();
        enc.write_image(&rgb, 8, 8, image::ExtendedColorType::Rgb8).unwrap();
    }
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
    let mut jpg_bytes = Vec::new();
    {
        let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg_bytes, 100);
        enc.set_icc_profile(linear_icc).unwrap();
        enc.write_image(&rgb, 8, 8, image::ExtendedColorType::Rgb8).unwrap();
    }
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
