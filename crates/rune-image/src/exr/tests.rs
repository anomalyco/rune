use super::*;
use crate::{ImageLimits, RasterFormat, RasterInfo, probe_raster, probe_raster_with_format};

fn push_attr(out: &mut Vec<u8>, name: &str, kind: &str, value: &[u8]) {
    out.extend_from_slice(name.as_bytes());
    out.push(0);
    out.extend_from_slice(kind.as_bytes());
    out.push(0);
    out.extend_from_slice(&(value.len() as i32).to_le_bytes());
    out.extend_from_slice(value);
}

fn box2i_bytes(x_min: i32, y_min: i32, x_max: i32, y_max: i32) -> [u8; 16] {
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&x_min.to_le_bytes());
    out[4..8].copy_from_slice(&y_min.to_le_bytes());
    out[8..12].copy_from_slice(&x_max.to_le_bytes());
    out[12..16].copy_from_slice(&y_max.to_le_bytes());
    out
}

fn chlist_bytes(channels: &[(&str, i32)]) -> Vec<u8> {
    let mut out = Vec::new();
    for &(name, pixel_type) in channels {
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        out.extend_from_slice(&pixel_type.to_le_bytes());
        out.extend_from_slice(&[0u8; 4]); // p_linear = 0, reserved = 0
        out.extend_from_slice(&1i32.to_le_bytes()); // x_sampling
        out.extend_from_slice(&1i32.to_le_bytes()); // y_sampling
    }
    out.push(0);
    out
}

fn build_exr_header(
    display_box: (i32, i32, i32, i32),
    data_box: (i32, i32, i32, i32),
    channels: &[(&str, i32)],
) -> Vec<u8> {
    let mut out = EXR_MAGIC.to_vec();
    out.extend_from_slice(&2u32.to_le_bytes()); // version 2, single-part scanline
    push_attr(&mut out, "channels", "chlist", &chlist_bytes(channels));
    push_attr(&mut out, "compression", "compression", &[0u8]); // NO_COMPRESSION
    push_attr(
        &mut out,
        "dataWindow",
        "box2i",
        &box2i_bytes(data_box.0, data_box.1, data_box.2, data_box.3),
    );
    push_attr(
        &mut out,
        "displayWindow",
        "box2i",
        &box2i_bytes(display_box.0, display_box.1, display_box.2, display_box.3),
    );
    push_attr(&mut out, "lineOrder", "lineOrder", &[0u8]); // INCREASING_Y
    push_attr(&mut out, "pixelAspectRatio", "float", &1.0f32.to_le_bytes());
    let mut center = [0u8; 8];
    center[0..4].copy_from_slice(&0.0f32.to_le_bytes());
    center[4..8].copy_from_slice(&0.0f32.to_le_bytes());
    push_attr(&mut out, "screenWindowCenter", "v2f", &center);
    push_attr(&mut out, "screenWindowWidth", "float", &1.0f32.to_le_bytes());
    out.push(0); // end of header
    out
}

/// Builds a valid uncompressed half-float (`HALF`, `pixel_type = 1`) RGBA OpenEXR file.
/// `pixels` are stored row-major as `[r, g, b, a]` IEEE 754 binary16 bit patterns.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn build_half_rgba_exr(w: u32, h: u32, pixels: &[[u16; 4]]) -> Vec<u8> {
    assert_eq!(pixels.len(), w as usize * h as usize);
    let mut out = build_exr_header(
        (0, 0, w as i32 - 1, h as i32 - 1),
        (0, 0, w as i32 - 1, h as i32 - 1),
        &[("A", 1), ("B", 1), ("G", 1), ("R", 1)],
    );
    let row_bytes = w as usize * 4 * 2;
    let chunk_bytes = 8 + row_bytes;
    let first_chunk = out.len() + h as usize * 8;
    for y in 0..h as usize {
        let offset = (first_chunk + y * chunk_bytes) as u64;
        out.extend_from_slice(&offset.to_le_bytes());
    }
    for y in 0..h as usize {
        out.extend_from_slice(&(y as i32).to_le_bytes());
        out.extend_from_slice(&(row_bytes as i32).to_le_bytes());
        let row = &pixels[y * w as usize..(y + 1) * w as usize];
        // Planar channels in alphabetical order: A, B, G, R.
        for ch in [3usize, 2, 1, 0] {
            for px in row {
                out.extend_from_slice(&px[ch].to_le_bytes());
            }
        }
    }
    out
}

#[test]
fn magic_sniffing_recognizes_openexr_and_rejects_other_bytes() {
    assert!(is_exr(&[0x76, 0x2f, 0x31, 0x01]));
    assert!(is_exr(&[0x76, 0x2f, 0x31, 0x01, 0x02, 0x00, 0x00, 0x00]));
    assert!(!is_exr(&[]));
    assert!(!is_exr(&[0x76, 0x2f, 0x31]));
    assert!(!is_exr(b"\x89PNG\r\n\x1a\n"));
    assert!(!is_exr(&[0xff, 0xd8, 0xff, 0xe0]));
}

#[test]
fn header_probe_reports_dimensions_and_enforces_limits_and_hostile_headers() {
    let rgba_hdr = build_exr_header((0, 0, 63, 31), (0, 0, 63, 31), &[("A", 1), ("B", 1), ("G", 1), ("R", 1)]);
    assert_eq!(dimensions_with_limits(&rgba_hdr, ImageLimits::new()), Ok((64, 32)));

    // Offset / negative displayWindow origin computes inclusive width & height accurately.
    let offset_hdr = build_exr_header((-10, -5, 53, 26), (-10, -5, 53, 26), &[("B", 2), ("G", 2), ("R", 2)]);
    assert_eq!(dimensions_with_limits(&offset_hdr, ImageLimits::new()), Ok((64, 32)));

    // RGBA32F requires 16 bytes/pixel; RGB32F requires 12 bytes/pixel.
    assert_eq!(
        dimensions_with_limits(&rgba_hdr, ImageLimits::new().with_max_alloc(64 * 32 * 16)),
        Ok((64, 32)),
    );
    assert!(
        dimensions_with_limits(&rgba_hdr, ImageLimits::new().with_max_alloc(64 * 32 * 16 - 1)).is_err(),
        "RGBA EXR must enforce 16-byte float source allocation budget"
    );
    assert_eq!(
        dimensions_with_limits(&offset_hdr, ImageLimits::new().with_max_alloc(64 * 32 * 12)),
        Ok((64, 32)),
    );
    assert!(
        dimensions_with_limits(&offset_hdr, ImageLimits::new().with_max_alloc(64 * 32 * 12 - 1)).is_err(),
        "RGB EXR must enforce 12-byte float source allocation budget"
    );

    // Side & pixel budgets.
    assert!(dimensions_with_limits(&rgba_hdr, ImageLimits::new().with_max_side(63)).is_err());
    assert!(dimensions_with_limits(&rgba_hdr, ImageLimits::new().with_max_pixels(64 * 32 - 1)).is_err());

    // Hostile header: tiny displayWindow hiding an oversized dataWindow must fail preflight.
    let spoofed_data = build_exr_header(
        (0, 0, 15, 15),
        (0, 0, 20_000, 20_000),
        &[("A", 1), ("B", 1), ("G", 1), ("R", 1)],
    );
    assert!(dimensions_with_limits(&spoofed_data, ImageLimits::new()).is_err());

    // Hostile overflow / inverted box2i bounds must fail without panicking.
    let overflow_box = build_exr_header(
        (i32::MIN, 0, i32::MAX, 0),
        (0, 0, 1, 1),
        &[("B", 2), ("G", 2), ("R", 2)],
    );
    assert!(dimensions_with_limits(&overflow_box, ImageLimits::new()).is_err());
    let inverted_box = build_exr_header(
        (10, 0, 5, 10),
        (0, 0, 1, 1),
        &[("B", 2), ("G", 2), ("R", 2)],
    );
    assert!(dimensions_with_limits(&inverted_box, ImageLimits::new()).is_err());

    // Bad version, unknown flags, and truncated headers all error cleanly.
    let mut bad_ver = rgba_hdr.clone();
    bad_ver[4] = 99;
    assert!(dimensions_with_limits(&bad_ver, ImageLimits::new()).is_err());

    let mut bad_flags = rgba_hdr.clone();
    bad_flags[6] = 0x80; // bit 23 set
    assert!(dimensions_with_limits(&bad_flags, ImageLimits::new()).is_err());

    assert!(dimensions_with_limits(&rgba_hdr[..4], ImageLimits::new()).is_err());
    assert!(dimensions_with_limits(&rgba_hdr[..8], ImageLimits::new()).is_err());
    assert!(dimensions_with_limits(&rgba_hdr[..rgba_hdr.len() - 1], ImageLimits::new()).is_err());
}

#[test]
fn probe_raster_reports_openexr_size_and_web_header_check_refuses_exr() {
    let hdr = build_exr_header((0, 0, 319, 179), (0, 0, 319, 179), &[("A", 1), ("B", 1), ("G", 1), ("R", 1)]);
    assert_eq!(
        probe_raster(&hdr, ImageLimits::new()),
        Ok(RasterInfo {
            encoded_size: [320, 180],
            upright_size: Some([320, 180]),
        }),
    );
    assert_eq!(
        probe_raster_with_format(&hdr, ImageLimits::new()),
        Ok((
            RasterInfo {
                encoded_size: [320, 180],
                upright_size: Some([320, 180]),
            },
            RasterFormat::Exr,
        )),
    );
    assert_eq!(
        crate::header::probe_dimensions_with_limits(&hdr, ImageLimits::new()),
        Ok((320, 180)),
    );
    // Web Chrome-only header check still refuses OpenEXR.
    let err = crate::header::check(&hdr).expect_err("web header::check must refuse OpenEXR");
    assert!(err.0.contains("Chrome"), "unexpected error: {err}");
}

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
#[test]
fn linear_f32_to_srgb_conversion_clamps_hdr_negative_nan_and_inf() {
    // 4x1 RGBA32F: black, linear 0.5 grey (~188 sRGB), HDR > 1.0, and NaN/±Inf.
    let rgba_raw: Vec<f32> = vec![
        0.0, 0.0, 0.0, 1.0,
        0.5, 0.5, 0.5, 0.5,
        2.5, -0.5, 1.0, 1.5,
        f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::NAN,
    ];
    let out = linear_rgba32f_to_srgb_rgba(4, 1, &rgba_raw).unwrap();
    assert_eq!(
        out,
        vec![
            0, 0, 0, 255,
            188, 188, 188, 128,
            255, 0, 255, 255,
            0, 0, 0, 0,
        ],
    );

    // 2x1 RGB32F sets opaque alpha=255 and maps non-finite values to 0.
    let rgb_raw: Vec<f32> = vec![0.5, 3.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY];
    let rgb_out = linear_rgb32f_to_srgb_rgba(2, 1, &rgb_raw).unwrap();
    assert_eq!(rgb_out, vec![188, 255, 0, 255, 0, 0, 0, 255]);

    // Row-streaming downsampler produces exact output dimensions and tone-mapped pixels.
    let uniform_rgba = [0.5f32, 0.5, 0.5, 1.0].repeat(16);
    let (dw, dh, down) = downsample_linear_rgba32f_to_srgb_rgba(4, 4, &uniform_rgba, 2, 2).unwrap();
    assert_eq!((dw, dh), (2, 2));
    assert_eq!(down, [188u8, 188, 188, 255].repeat(4));

    let uniform_rgb = [0.5f32, 0.0, 2.0].repeat(16);
    let (rw, rh, rdown) = downsample_linear_rgb32f_to_srgb_rgba(4, 4, &uniform_rgb, 2, 2).unwrap();
    assert_eq!((rw, rh), (2, 2));
    assert_eq!(rdown, [188u8, 0, 255, 255].repeat(4));
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn manifest_declares_opt_in_exr_feature_and_forwards_from_rune() {
    let image_manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .expect("read crates/rune-image/Cargo.toml");
    let rune_manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../rune/Cargo.toml"))
        .expect("read crates/rune/Cargo.toml");
    assert!(
        image_manifest.lines().any(|l| l.trim() == r#"exr = ["dep:exr"]"#),
        "rune-image Cargo.toml must declare opt-in `exr = [\"dep:exr\"]`"
    );
    assert!(
        rune_manifest.lines().any(|l| l.trim() == r#"exr = ["rune-image/exr"]"#),
        "rune Cargo.toml must forward `exr = [\"rune-image/exr\"]`"
    );
    let image_default = image_manifest
        .lines()
        .find(|l| l.starts_with("default = ["))
        .expect("rune-image default feature line");
    assert!(!image_default.contains("\"exr\""), "exr must stay opt-in on rune-image");
    let rune_default = rune_manifest
        .lines()
        .find(|l| l.starts_with("default = ["))
        .expect("rune default feature line");
    assert!(!rune_default.contains("\"exr\""), "exr must stay opt-in on rune");
}

#[cfg(all(not(feature = "exr"), not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[test]
fn exr_bytes_error_cleanly_when_feature_disabled() {
    let half_exr = build_half_rgba_exr(2, 2, &[[0x3C00, 0x3800, 0x0000, 0x3C00]; 4]);
    let err = crate::decode(&half_exr).err().expect("EXR must fail without `exr` feature");
    assert!(err.0.contains("`exr`"), "unexpected error: {err}");

    let cache = crate::ImageCache::new(std::sync::Arc::new(|| {}));
    let img = cache.load(half_exr);
    assert!(img.wait().is_err());
    assert!(img.error().is_some());
}

#[cfg(all(feature = "exr", not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[test]
fn decode_rgba32f_exr_roundtrip_srgb_and_nan_inf_clamping() {
    use exr::prelude::{Image as ExrImage, SpecificChannels, Vec2, WritableImage};
    use std::io::Cursor;

    let pixels: [[f32; 4]; 4] = [
        [0.0, 0.0, 0.0, 1.0],
        [0.5, 0.5, 0.5, 1.0],
        [2.5, -0.5, 1.0, 1.0],
        [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::NAN],
    ];
    let mut exr_bytes = Vec::new();
    ExrImage::from_channels(
        (4usize, 1usize),
        SpecificChannels::rgba(|pos: Vec2<usize>| {
            let p = pixels[pos.x()];
            (p[0], p[1], p[2], p[3])
        }),
    )
    .write()
    .to_buffered(&mut Cursor::new(&mut exr_bytes))
    .expect("encode RGBA32F EXR");
    assert!(is_exr(&exr_bytes));

    let cache = crate::ImageCache::new(std::sync::Arc::new(|| {}));
    let img = cache.load(exr_bytes);
    assert_eq!(img.wait(), Ok([4, 1]));
    let (w, h, rgba) = img.to_rgba().expect("decoded RGBA");
    assert_eq!((w, h), (4, 1));
    assert_eq!(
        rgba,
        vec![
            0, 0, 0, 255,
            188, 188, 188, 255,
            255, 0, 255, 255,
            0, 0, 0, 0,
        ],
    );
}

#[cfg(all(feature = "exr", not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[test]
fn decode_rgb32f_exr_defaults_alpha_to_opaque() {
    use exr::prelude::{Image as ExrImage, SpecificChannels, Vec2, WritableImage};
    use std::io::Cursor;

    let pixels: [[f32; 3]; 2] = [[0.5, 0.0, 1.0], [f32::NAN, 4.0, -2.0]];
    let mut exr_bytes = Vec::new();
    ExrImage::from_channels(
        (2usize, 1usize),
        SpecificChannels::rgb(|pos: Vec2<usize>| {
            let p = pixels[pos.x()];
            (p[0], p[1], p[2])
        }),
    )
    .write()
    .to_buffered(&mut Cursor::new(&mut exr_bytes))
    .expect("encode RGB32F EXR");

    let decoded = crate::decode(&exr_bytes).expect("decode RGB32F EXR");
    assert_eq!((decoded.mips[0].width, decoded.mips[0].height), (2, 1));
    assert_eq!(
        &*decoded.mips[0].pixels,
        &[188, 0, 255, 255, 0, 255, 0, 255],
    );
}

#[cfg(all(feature = "exr", not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[test]
fn decode_half_float_exr_and_file_scaled_with_limits_enforces_float_budget() {
    // 16x8 half-float RGBA EXR: linear (0.5, 1.0, 0.0, 1.0) = [0x3800, 0x3C00, 0x0000, 0x3C00].
    let half_exr = build_half_rgba_exr(16, 8, &[[0x3800, 0x3C00, 0x0000, 0x3C00]; 16 * 8]);

    let dir = std::env::temp_dir().join(format!("rune-image-exr-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("half.exr");
    std::fs::write(&path, &half_exr).unwrap();

    let cache = crate::ImageCache::new(std::sync::Arc::new(|| {}));
    // Full-size file decode.
    let full = cache.file(&path, 16.0, 1.0);
    assert_eq!(full.wait(), Ok([16, 8]));
    let (fw, fh, frgba) = full.to_rgba().unwrap();
    assert_eq!((fw, fh), (16, 8));
    assert_eq!(&frgba[..4], &[188, 255, 0, 255]);

    // Scaled file decode within exact 16-byte/pixel float source budget (16 * 8 * 16 = 2048 B).
    let scaled_ok = cache.file_scaled_with_limits(
        &path,
        8.0,
        1.0,
        ImageLimits::new().with_max_alloc(16 * 8 * 16),
    );
    assert_eq!(scaled_ok.wait(), Ok([8, 4]));
    let (sw, sh, srgba) = scaled_ok.to_rgba().unwrap();
    assert_eq!((sw, sh), (8, 4));
    assert_eq!(&srgba[..4], &[188, 255, 0, 255]);

    // Budget larger than RGBA8 (16*8*4 = 512 B) but smaller than RGBA32F (2048 B) must error.
    let over = cache.file_scaled_with_limits(
        &path,
        8.0,
        1.0,
        ImageLimits::new().with_max_alloc(1024),
    );
    assert!(over.wait().is_err(), "16-bpp float EXR must reject max_alloc < total_bytes");

    // Raising max_source_alloc while keeping output max_alloc tight succeeds.
    let raised = cache.file_scaled_with_limits(
        &path,
        8.0,
        1.0,
        ImageLimits::new()
            .with_max_alloc(8 * 4 * 4)
            .with_max_source_alloc(16 * 8 * 16),
    );
    assert_eq!(raised.wait(), Ok([8, 4]));

    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(all(feature = "exr", not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[test]
fn truncated_and_corrupt_exr_return_structured_error() {
    let valid = build_half_rgba_exr(4, 4, &[[0x3C00, 0x3C00, 0x3C00, 0x3C00]; 16]);
    for cut in [4, 8, 24, valid.len() / 2, valid.len() - 4] {
        assert!(
            crate::decode(&valid[..cut]).is_err(),
            "truncated EXR at {cut} bytes must return Err"
        );
    }
    // Header-only EXR with no offset table or pixel data.
    let hdr_only = build_exr_header((0, 0, 3, 3), (0, 0, 3, 3), &[("A", 1), ("B", 1), ("G", 1), ("R", 1)]);
    assert!(crate::decode(&hdr_only).is_err());
}
