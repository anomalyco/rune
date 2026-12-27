//! Compile, manifest, and runtime guards for Rune's opt-out raster codec features
//! (`png`, `jpeg`, `gif`, `webp`, `bmp`, `ico`, `icc`).

#[test]
fn raster_codec_features_are_default_on_and_opt_out_cleanly_across_manifests() {
    let rune_manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .expect("read crates/rune/Cargo.toml");
    let image_manifest = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rune-image/Cargo.toml"
    ))
    .expect("read crates/rune-image/Cargo.toml");
    let transfer_manifest = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rune-transfer/Cargo.toml"
    ))
    .expect("read crates/rune-transfer/Cargo.toml");

    let rune_default = rune_manifest
        .lines()
        .find(|line| line.trim_start().starts_with("default = ["))
        .expect("crates/rune/Cargo.toml default line");
    let image_default = image_manifest
        .lines()
        .find(|line| line.trim_start().starts_with("default = ["))
        .expect("crates/rune-image/Cargo.toml default line");

    for feat in ["png", "jpeg", "gif", "webp", "bmp", "ico", "icc"] {
        assert!(
            rune_default.contains(&format!(r#""{feat}""#)),
            "rune default must include `{feat}`: {rune_default}"
        );
        assert!(
            image_default.contains(&format!(r#""{feat}""#)),
            "rune-image default must include `{feat}`: {image_default}"
        );
    }

    assert!(
        rune_manifest.contains(
            r#"png = ["text-full", "rune-image/png", "rune-text/png", "rune-transfer/png", "dep:rune-codecs", "rune-host/png", "rune-shell/png", "rune-devtools/png"]"#
        ),
        "rune `png` feature must forward to text-full, rune-image, rune-text, rune-transfer, and optional dep:rune-codecs"
    );
    assert!(
        !rune_manifest.contains("dep:png"),
        "rune manifest must not reintroduce optional dep:png"
    );
    assert!(
        !rune_manifest.contains("dep:image"),
        "rune manifest must not reintroduce optional dep:image"
    );
    for feat in ["jpeg", "gif", "webp", "bmp", "ico", "icc"] {
        assert!(
            rune_manifest.contains(&format!(r#"{feat} = ["rune-image?/{feat}"]"#)),
            "rune `{feat}` feature must forward to `rune-image?/{feat}`"
        );
    }
    assert!(
        !rune_default.contains(r#""jpeg-encode""#),
        "rune default must not enable opt-in `jpeg-encode`: {rune_default}"
    );
    assert!(
        !image_default.contains(r#""jpeg-encode""#),
        "rune-image default must not enable opt-in `jpeg-encode`: {image_default}"
    );
    assert!(
        rune_manifest.contains(r#"jpeg-encode = ["rune-image?/jpeg-encode"]"#),
        "rune `jpeg-encode` feature must forward to `rune-image?/jpeg-encode`"
    );
    assert!(
        rune_default.contains(r#""animated""#),
        "rune default must include `animated`: {rune_default}"
    );
    assert!(
        image_default.contains(r#""animated""#),
        "rune-image default must include `animated`: {image_default}"
    );
    assert!(
        rune_manifest
            .lines()
            .any(|line| line.trim() == r#"animated = ["rune-image?/animated"]"#),
        "rune `animated` feature must forward to `rune-image?/animated`"
    );

    assert!(
        transfer_manifest.contains(r#"png = ["rune-image/png", "dep:rune-codecs"]"#),
        "rune-transfer `png` feature must wire directly to rune-image/png and dep:rune-codecs without dep:png, dep:image, or arboard/image-data"
    );
    assert!(
        !transfer_manifest.contains("image-data"),
        "rune-transfer must not enable arboard/image-data"
    );
    for line in transfer_manifest.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("arboard = {") {
            assert!(
                !trimmed.contains("image-data"),
                "arboard dependency must not unconditionally enable image-data: {line}"
            );
        }
    }
}

#[test]
fn stored_png_clipboard_and_drag_encoding_works_independent_of_png_feature() {
    let rgba = [255u8, 0, 128, 255, 10, 20, 30, 128];
    let cb = rune::ClipboardImage::from_rgba(2, 1, &rgba).expect("encode clipboard RGBA");
    assert_eq!(cb.size(), (2, 1));
    assert!(cb.png().starts_with(b"\x89PNG\r\n\x1a\n"));

    let drag = rune::DragImage::rgba(2, 1, &rgba).expect("encode drag RGBA");
    assert!(drag.png_data().starts_with(b"\x89PNG\r\n\x1a\n"));
}

#[cfg(not(feature = "png"))]
#[test]
fn png_disabled_returns_unsupported_errors_for_tray_and_image_decode() {
    use std::sync::Arc;

    let rgba = [255u8, 0, 0, 255];
    let png = rune::ClipboardImage::from_rgba(1, 1, &rgba).expect("stored PNG").png().to_vec();

    assert_eq!(rune::TrayIcon::from_png(&png), Err(rune::TrayError::Unsupported));
    assert_eq!(rune::TrayIcon::from_png_resized(&png, 16), Err(rune::TrayError::Unsupported));

    let cache = rune::ImageCache::new(Arc::new(|| {}));
    let img = cache.load(png.clone());
    let err = img.wait().expect_err("PNG load must fail without `png` feature");
    assert!(err.0.contains("`png`"), "expected `png` feature hint: {err}");

    let cover_err = rune::raster_rgba_cover(&png, 16, rune::ImageLimits::new())
        .expect_err("cover PNG must fail without `png` feature");
    assert!(cover_err.0.contains("`png`"), "expected `png` feature hint: {cover_err}");

    let contain_err = rune::raster_rgba_contain(&png, 16, 16, rune::ImageLimits::new())
        .expect_err("contain PNG must fail without `png` feature");
    assert!(contain_err.0.contains("`png`"), "expected `png` feature hint: {contain_err}");
}

#[cfg(feature = "png")]
#[test]
fn encode_png_rgba8_roundtrips_through_rune_reexport() {
    let rgba: Vec<u8> = [
        [255u8, 0, 128, 255],
        [10, 20, 30, 128],
        [0, 0, 0, 0],
        [200, 150, 50, 0],
    ]
    .into_iter()
    .flatten()
    .collect();
    let png = rune::encode_png_rgba8(2, 2, &rgba).expect("encode PNG RGBA8");
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    let preserved = rune::image::png_rgba8_with_options(
        &png,
        rune::image::PngDecodeOptions::new()
            .with_color_space_conversion(rune::image::ColorSpaceConversion::None),
    )
    .expect("decode PNG RGBA8 via rune::image facade with ColorSpaceConversion::None");
    assert_eq!(preserved.dimensions(), (2, 2));
    assert_eq!(preserved.into_raw(), rgba);
    let (info, format) = rune::probe_raster_with_format(&png, rune::ImageLimits::new())
        .expect("probe encoded PNG");
    assert_eq!(format, rune::RasterFormat::Png);
    assert_eq!(info.encoded_size, [2, 2]);
    assert_eq!(info.upright_size, Some([2, 2]));

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        let (cw, ch, contain) =
            rune::raster_rgba_contain(&png, 4, 4, rune::ImageLimits::new())
                .expect("contain decode encoded PNG");
        assert_eq!((cw, ch), (2, 2));
        assert_eq!(contain, rgba);

        let cover = rune::raster_rgba_cover(&png, 2, rune::ImageLimits::new())
            .expect("cover decode encoded PNG");
        assert_eq!(cover, rgba);
    }

    let tight = rune::ImageLimits::new().with_max_side(1);
    assert!(
        rune::image::png_rgba8_with_limits(&png, tight).is_err(),
        "2x2 PNG must fail under max_side(1)"
    );
    let exact = rune::ImageLimits::new()
        .with_max_side(2)
        .with_max_pixels(4)
        .with_max_alloc(16);
    let decoded = rune::image::png_rgba8_with_limits(&png, exact)
        .expect("png_rgba8_with_limits through rune::image re-export");
    assert_eq!(decoded.dimensions(), (2, 2));
    assert_eq!(decoded.into_raw(), rgba);

    let combined_opts = rune::image::PngDecodeOptions::new()
        .with_color_space_conversion(rune::image::ColorSpaceConversion::None)
        .with_limits(exact);
    assert_eq!(
        rune::image::png_rgba8_with_options(&png, combined_opts)
            .expect("png_rgba8_with_options with limits through rune::image re-export")
            .into_raw(),
        rgba
    );
    assert!(
        rune::image::png_rgba8_with_options(&png, combined_opts.with_limits(tight)).is_err(),
        "png_rgba8_with_options with tight limits must fail through rune::image re-export"
    );
}

#[cfg(not(feature = "png"))]
#[test]
fn png_disabled_returns_feature_error_for_encode_png_rgba8() {
    let err = rune::encode_png_rgba8(1, 1, &[255, 0, 0, 255])
        .expect_err("encode_png_rgba8 must fail without `png` feature");
    assert!(err.0.contains("`png`"), "expected `png` feature hint: {err}");
}

#[cfg(feature = "webp")]
#[test]
fn encode_webp_lossless_roundtrips_through_rune_reexport() {
    let rgba: Vec<u8> = [
        [255u8, 0, 128, 255],
        [10, 20, 30, 128],
        [0, 0, 0, 0],
        [200, 150, 50, 0],
    ]
    .into_iter()
    .flatten()
    .collect();
    let webp = rune::encode_webp_lossless(2, 2, &rgba).expect("encode lossless WebP");
    assert!(
        webp.len() >= 16
            && &webp[..4] == b"RIFF"
            && &webp[8..12] == b"WEBP"
            && &webp[12..16] == b"VP8L",
        "expected RIFF/WEBP/VP8L lossless header"
    );
    let (info, format) = rune::probe_raster_with_format(&webp, rune::ImageLimits::new())
        .expect("probe encoded lossless WebP");
    assert_eq!(format, rune::RasterFormat::Webp);
    assert_eq!(info.encoded_size, [2, 2]);
    assert_eq!(info.upright_size, Some([2, 2]));

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        let decoded = rune::raster_rgba_cover(&webp, 2, rune::ImageLimits::new())
            .expect("decode encoded lossless WebP");
        assert_eq!(decoded, rgba);

        // Non-square 4x2 lossless WebP round-trips uncropped without upscaling through
        // `rune::raster_rgba_contain`, and downsamples aspect-preserving into 2x2 -> 2x1.
        let rect_rgba: Vec<u8> = [
            [255u8, 0, 128, 255],
            [10, 20, 30, 128],
            [0, 0, 0, 0],
            [200, 150, 50, 0],
            [255, 0, 128, 255],
            [10, 20, 30, 128],
            [0, 0, 0, 0],
            [200, 150, 50, 0],
        ]
        .into_iter()
        .flatten()
        .collect();
        let rect_webp = rune::encode_webp_lossless(4, 2, &rect_rgba)
            .expect("encode non-square lossless WebP");
        let (cw, ch, contain_exact) =
            rune::raster_rgba_contain(&rect_webp, 8, 8, rune::ImageLimits::new())
                .expect("contain decode non-square lossless WebP");
        assert_eq!((cw, ch), (4, 2));
        assert_eq!(contain_exact, rect_rgba);

        let (dw, dh, contain_down) =
            rune::raster_rgba_contain(&rect_webp, 2, 2, rune::ImageLimits::new())
                .expect("contain downsample non-square lossless WebP");
        assert_eq!((dw, dh), (2, 1));
        assert_eq!(contain_down.len(), 2 * 4);
    }
}

#[cfg(not(feature = "webp"))]
#[test]
fn webp_disabled_returns_feature_error_for_encode_webp_lossless() {
    let err = rune::encode_webp_lossless(1, 1, &[255, 0, 0, 255])
        .expect_err("encode_webp_lossless must fail without `webp` feature");
    assert!(err.0.contains("`webp`"), "expected `webp` feature hint: {err}");
}

#[cfg(feature = "jpeg-encode")]
#[test]
fn encode_jpeg_rgb8_roundtrips_through_rune_reexport() {
    let rgb = [210u8, 45, 90, 210, 45, 90, 210, 45, 90, 210, 45, 90];
    let jpg = rune::encode_jpeg_rgb8(2, 2, &rgb, 95).expect("encode JPEG");
    assert!(jpg.starts_with(&[0xFF, 0xD8, 0xFF, 0xE0]));
    assert!(jpg.ends_with(&[0xFF, 0xD9]));
    let (info, format) = rune::probe_raster_with_format(&jpg, rune::ImageLimits::new())
        .expect("probe encoded JPEG");
    assert_eq!(format, rune::RasterFormat::Jpeg);
    assert_eq!(info.encoded_size, [2, 2]);
    assert_eq!(info.upright_size, Some([2, 2]));
}

#[cfg(not(feature = "jpeg-encode"))]
#[test]
fn jpeg_encode_disabled_returns_feature_error_for_encode_jpeg_rgb8() {
    let err = rune::encode_jpeg_rgb8(1, 1, &[255, 0, 0], 85)
        .expect_err("encode_jpeg_rgb8 must fail without `jpeg-encode` feature");
    assert!(err.0.contains("`jpeg-encode`"), "expected `jpeg-encode` feature hint: {err}");
}
