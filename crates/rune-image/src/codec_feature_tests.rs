//! Unit tests for granular opt-out raster codec features (`png`, `jpeg`, `gif`, `webp`, `bmp`,
//! `ico`, `icc`) and pure-Rust `cICP` gamut tagging + AVIF D4 orientation transforms.

#[cfg(feature = "runtime")]
use crate::ColorGamut;
#[cfg(feature = "runtime")]
use crate::icc::{self, RgbColorAction, RgbaColorAction};

/// Builds a minimal valid-framing PNG datastream containing `IHDR`, optional extra chunks,
/// empty `IDAT`, and `IEND` using pure Rust (zero external codec dependencies).
#[cfg(feature = "runtime")]
fn build_minimal_png(extra_pre_idat: &[(&[u8; 4], &[u8])], extra_post_idat: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let push_chunk = |out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&[0, 0, 0, 0]); // CRC ignored by header/cICP scanners
    };
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&4u32.to_be_bytes());
    ihdr[4..8].copy_from_slice(&4u32.to_be_bytes());
    ihdr[8] = 8;
    ihdr[9] = 6;
    push_chunk(&mut out, b"IHDR", &ihdr);
    for (kind, data) in extra_pre_idat {
        push_chunk(&mut out, kind, data);
    }
    push_chunk(&mut out, b"IDAT", &[]);
    for (kind, data) in extra_post_idat {
        push_chunk(&mut out, kind, data);
    }
    push_chunk(&mut out, b"IEND", &[]);
    out
}

#[cfg(feature = "runtime")]
#[test]
fn pure_rust_cicp_gamut_tagging_works_independent_of_icc_feature() {
    assert_eq!(icc::cicp_gamut(12, 13, 0, true), Some(ColorGamut::DisplayP3));
    assert_eq!(icc::cicp_gamut(12, 1, 0, true), Some(ColorGamut::DisplayP3));
    assert_eq!(icc::cicp_gamut(9, 13, 0, true), Some(ColorGamut::Bt2020));
    assert_eq!(icc::cicp_gamut(1, 13, 0, true), Some(ColorGamut::Srgb));
    assert_eq!(icc::cicp_gamut(12, 13, 0, false), None);
    assert_eq!(icc::cicp_gamut(12, 13, 1, true), None);
    assert_eq!(icc::cicp_gamut(12, 16, 0, true), None);

    let p3_png = build_minimal_png(&[(b"cICP", &[12, 13, 0, 1])], &[]);
    assert_eq!(icc::png_cicp_gamut(&p3_png), Some(ColorGamut::DisplayP3));

    let bt2020_png = build_minimal_png(&[(b"cICP", &[9, 13, 0, 1])], &[]);
    assert_eq!(icc::png_cicp_gamut(&bt2020_png), Some(ColorGamut::Bt2020));

    let srgb_png = build_minimal_png(&[(b"cICP", &[1, 13, 0, 1])], &[]);
    assert_eq!(icc::png_cicp_gamut(&srgb_png), Some(ColorGamut::Srgb));

    let post_idat = build_minimal_png(&[], &[(b"cICP", &[12, 13, 0, 1])]);
    assert_eq!(icc::png_cicp_gamut(&post_idat), None);

    assert!(matches!(
        icc::classify_rgba(None, Some(ColorGamut::DisplayP3)),
        RgbaColorAction::Keep(ColorGamut::DisplayP3)
    ));
    assert!(matches!(
        icc::classify_rgb(None, Some(ColorGamut::Bt2020)),
        RgbColorAction::Keep(ColorGamut::Bt2020)
    ));

    let mut rgba = [200u8, 40, 20, 255];
    assert_eq!(icc::apply_rgba(None, Some(ColorGamut::DisplayP3), &mut rgba), ColorGamut::DisplayP3);
    assert_eq!(rgba, [200, 40, 20, 255]);

    let mut rgb = [200u8, 40, 20];
    assert_eq!(icc::apply_rgb(None, Some(ColorGamut::Bt2020), &mut rgb), ColorGamut::Bt2020);
    assert_eq!(rgb, [200, 40, 20]);
}

#[cfg(all(feature = "runtime", not(feature = "icc")))]
#[test]
fn icc_disabled_skips_embedded_profiles_while_preserving_cicp() {
    let fake_icc = [0xAAu8; 64];
    let mut rgba = [100u8, 150, 200, 255];
    assert_eq!(icc::apply_rgba(Some(&fake_icc), None, &mut rgba), ColorGamut::Srgb);
    assert_eq!(rgba, [100, 150, 200, 255]);

    assert_eq!(
        icc::apply_rgba(Some(&fake_icc), Some(ColorGamut::DisplayP3), &mut rgba),
        ColorGamut::DisplayP3
    );
    assert_eq!(rgba, [100, 150, 200, 255]);

    icc::convert_rgba_to_srgb(Some(&fake_icc), &mut rgba);
    assert_eq!(rgba, [100, 150, 200, 255]);
}

#[cfg(feature = "runtime")]
#[test]
fn avif_orientation_pure_rust_apply_rgba_handles_all_d4_transforms() {
    use crate::avif::orientation::AvifOrientation;

    // 2x3 image with unique pixels:
    // (0,0)=1  (1,0)=2
    // (0,1)=3  (1,1)=4
    // (0,2)=5  (1,2)=6
    let src = vec![
        1, 0, 0, 255, 2, 0, 0, 255,
        3, 0, 0, 255, 4, 0, 0, 255,
        5, 0, 0, 255, 6, 0, 0, 255,
    ];
    let tags = |px: &[u8]| px.as_chunks::<4>().0.iter().map(|p| p[0]).collect::<Vec<_>>();

    // Identity
    let (w, h, out) = AvifOrientation::IDENTITY.apply_rgba(2, 3, src.clone()).unwrap();
    assert_eq!((w, h, tags(&out)), (2, 3, vec![1, 2, 3, 4, 5, 6]));

    // 90° CW (irot = 3 -> 270° CCW = 90° CW):
    // 5 3 1
    // 6 4 2
    let mut rot90 = AvifOrientation::IDENTITY;
    rot90.apply_irot(3);
    let (w, h, out) = rot90.apply_rgba(2, 3, src.clone()).unwrap();
    assert_eq!((w, h, tags(&out)), (3, 2, vec![5, 3, 1, 6, 4, 2]));

    // 180° (irot = 2):
    // 6 5 / 4 3 / 2 1
    let mut rot180 = AvifOrientation::IDENTITY;
    rot180.apply_irot(2);
    let (w, h, out) = rot180.apply_rgba(2, 3, src.clone()).unwrap();
    assert_eq!((w, h, tags(&out)), (2, 3, vec![6, 5, 4, 3, 2, 1]));

    // 270° CW (irot = 1 -> 90° CCW):
    // 2 4 6
    // 1 3 5
    let mut rot270 = AvifOrientation::IDENTITY;
    rot270.apply_irot(1);
    let (w, h, out) = rot270.apply_rgba(2, 3, src.clone()).unwrap();
    assert_eq!((w, h, tags(&out)), (3, 2, vec![2, 4, 6, 1, 3, 5]));

    // Horizontal flip (imir = 1):
    // 2 1 / 4 3 / 6 5
    let mut fliph = AvifOrientation::IDENTITY;
    fliph.apply_imir(1);
    let (w, h, out) = fliph.apply_rgba(2, 3, src.clone()).unwrap();
    assert_eq!((w, h, tags(&out)), (2, 3, vec![2, 1, 4, 3, 6, 5]));

    // Vertical flip (imir = 0):
    // 5 6 / 3 4 / 1 2
    let mut flipv = AvifOrientation::IDENTITY;
    flipv.apply_imir(0);
    let (w, h, out) = flipv.apply_rgba(2, 3, src).unwrap();
    assert_eq!((w, h, tags(&out)), (2, 3, vec![5, 6, 3, 4, 1, 2]));
}

#[cfg(all(feature = "runtime", not(all(target_arch = "wasm32", target_os = "unknown")), not(feature = "png")))]
#[test]
fn disabled_png_codec_reports_feature_name() {
    let png = build_minimal_png(&[], &[]);
    let err = crate::decode(&png).err().expect("PNG should fail without `png`");
    assert!(err.0.contains("`png`"), "expected `png` in error: {err}");
    let cover_err = crate::raster_rgba_cover(&png, 16, crate::ImageLimits::new())
        .expect_err("cover PNG should fail without `png`");
    assert!(cover_err.0.contains("`png`"), "expected `png` in cover error: {cover_err}");
    let contain_err = crate::raster_rgba_contain(&png, 16, 16, crate::ImageLimits::new())
        .expect_err("contain PNG should fail without `png`");
    assert!(contain_err.0.contains("`png`"), "expected `png` in contain error: {contain_err}");
}

#[cfg(all(feature = "runtime", not(all(target_arch = "wasm32", target_os = "unknown")), not(feature = "jpeg")))]
#[test]
fn disabled_jpeg_codec_reports_feature_name() {
    let jpeg = [0xffu8, 0xd8, 0xff, 0xe0, 0x00, 0x10];
    let err = crate::decode(&jpeg).err().expect("JPEG should fail without `jpeg`");
    assert!(err.0.contains("`jpeg`"), "expected `jpeg` in error: {err}");
    let cover_err = crate::raster_rgba_cover(&jpeg, 16, crate::ImageLimits::new())
        .expect_err("cover JPEG should fail without `jpeg`");
    assert!(cover_err.0.contains("`jpeg`"), "expected `jpeg` in cover error: {cover_err}");
    let contain_err = crate::raster_rgba_contain(&jpeg, 16, 16, crate::ImageLimits::new())
        .expect_err("contain JPEG should fail without `jpeg`");
    assert!(contain_err.0.contains("`jpeg`"), "expected `jpeg` in contain error: {contain_err}");
}

#[cfg(all(feature = "runtime", not(all(target_arch = "wasm32", target_os = "unknown")), not(feature = "gif")))]
#[test]
fn disabled_gif_codec_reports_feature_name() {
    let gif = b"GIF89a\x01\x00\x01\x00\x00\x00\x00;";
    let err = crate::decode(gif).err().expect("GIF should fail without `gif`");
    assert!(err.0.contains("`gif`"), "expected `gif` in error: {err}");
    let cover_err = crate::raster_rgba_cover(gif, 16, crate::ImageLimits::new())
        .expect_err("cover GIF should fail without `gif`");
    assert!(cover_err.0.contains("`gif`"), "expected `gif` in cover error: {cover_err}");
    let contain_err = crate::raster_rgba_contain(gif, 16, 16, crate::ImageLimits::new())
        .expect_err("contain GIF should fail without `gif`");
    assert!(contain_err.0.contains("`gif`"), "expected `gif` in contain error: {contain_err}");
}

#[cfg(all(feature = "runtime", not(all(target_arch = "wasm32", target_os = "unknown")), not(feature = "webp")))]
#[test]
fn disabled_webp_codec_reports_feature_name() {
    let webp = b"RIFF\x10\x00\x00\x00WEBPVP8 ";
    let err = crate::decode(webp).err().expect("WebP should fail without `webp`");
    assert!(err.0.contains("`webp`"), "expected `webp` in error: {err}");
    let cover_err = crate::raster_rgba_cover(webp, 16, crate::ImageLimits::new())
        .expect_err("cover WebP should fail without `webp`");
    assert!(cover_err.0.contains("`webp`"), "expected `webp` in cover error: {cover_err}");
    let contain_err = crate::raster_rgba_contain(webp, 16, 16, crate::ImageLimits::new())
        .expect_err("contain WebP should fail without `webp`");
    assert!(contain_err.0.contains("`webp`"), "expected `webp` in contain error: {contain_err}");
}

#[cfg(all(feature = "runtime", not(all(target_arch = "wasm32", target_os = "unknown")), not(feature = "bmp")))]
#[test]
fn disabled_bmp_codec_reports_feature_name() {
    let bmp = b"BM\x36\x00\x00\x00\x00\x00\x00\x00\x36\x00\x00\x00";
    let err = crate::decode(bmp).err().expect("BMP should fail without `bmp`");
    assert!(err.0.contains("`bmp`"), "expected `bmp` in error: {err}");
    let cover_err = crate::raster_rgba_cover(bmp, 16, crate::ImageLimits::new())
        .expect_err("cover BMP should fail without `bmp`");
    assert!(cover_err.0.contains("`bmp`"), "expected `bmp` in cover error: {cover_err}");
    let contain_err = crate::raster_rgba_contain(bmp, 16, 16, crate::ImageLimits::new())
        .expect_err("contain BMP should fail without `bmp`");
    assert!(contain_err.0.contains("`bmp`"), "expected `bmp` in contain error: {contain_err}");
}

#[cfg(all(feature = "runtime", not(all(target_arch = "wasm32", target_os = "unknown")), not(feature = "ico")))]
#[test]
fn disabled_ico_codec_reports_feature_name() {
    let ico = [0x00u8, 0x00, 0x01, 0x00, 0x01, 0x00];
    let err = crate::decode(&ico).err().expect("ICO should fail without `ico`");
    assert!(err.0.contains("`ico`"), "expected `ico` in error: {err}");
    let cover_err = crate::raster_rgba_cover(&ico, 16, crate::ImageLimits::new())
        .expect_err("cover ICO should fail without `ico`");
    assert!(cover_err.0.contains("`ico`"), "expected `ico` in cover error: {cover_err}");
    let contain_err = crate::raster_rgba_contain(&ico, 16, 16, crate::ImageLimits::new())
        .expect_err("contain ICO should fail without `ico`");
    assert!(contain_err.0.contains("`ico`"), "expected `ico` in contain error: {contain_err}");
}

#[test]
fn rune_image_manifest_keeps_default_codecs_on_and_optional() {
    let manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .expect("read crates/rune-image/Cargo.toml");
    let default_line = manifest
        .lines()
        .find(|l| l.trim_start().starts_with("default = ["))
        .expect("default feature line");
    for feat in ["png", "jpeg", "gif", "webp", "bmp", "ico", "icc"] {
        assert!(
            default_line.contains(&format!(r#""{feat}""#)),
            "feature `{feat}` must remain enabled in rune-image default: {default_line}"
        );
        assert!(
            manifest.lines().any(|l| l.trim_start().starts_with(&format!("{feat} = ["))),
            "feature `{feat}` must be declared in crates/rune-image/Cargo.toml"
        );
    }
    for dep in ["rune-jpeg = {", "rune-webp = {", "rune-exr = {", "rune-codecs = {"] {
        let first = manifest
            .lines()
            .find(|l| l.trim_start().starts_with(dep))
            .unwrap_or_else(|| panic!("missing dependency `{dep}`"));
        assert!(first.contains("optional = true"), "`{dep}` must be optional: {first}");
    }
    for removed in [
        "png = {",
        "gif = {",
        "jpeg = {",
        "webp = {",
        "exr = {",
        "zune-jpeg",
        "zune-core",
        "image-webp",
        "byteorder-lite",
        "quick-error",
        "half = {",
        "zerocopy",
        "multiversion",
        "fdeflate",
        "weezl",
        "flate2",
        "miniz_oxide",
        "crc32fast",
        "simd-adler32",
        "adler2",
    ] {
        assert!(
            !manifest.lines().any(|l| {
                let t = l.trim_start();
                !t.starts_with('#') && t.starts_with(removed)
            }),
            "crates/rune-image/Cargo.toml must not depend on removed external crate `{removed}`"
        );
    }
    assert!(
        !manifest.contains("jpeg-decoder"),
        "crates/rune-image/Cargo.toml must not depend on duplicate jpeg-decoder"
    );
    for feat in ["png", "jpeg", "gif", "webp", "bmp", "ico"] {
        let line = manifest
            .lines()
            .find(|l| l.trim_start().starts_with(&format!("{feat} = [")))
            .unwrap_or_else(|| panic!("missing feature `{feat}`"));
        assert!(
            !line.contains(r#""dep:image""#),
            "default codec feature `{feat}` must not pull `dep:image`: {line}"
        );
    }
    assert!(
        !manifest.contains("wasm-image"),
        "crates/rune-image/Cargo.toml must not declare duplicate renamed image dependency"
    );
    assert!(
        !default_line.contains(r#""svg-text""#),
        "feature `svg-text` must remain opt-in and off by default: {default_line}"
    );
    assert!(
        manifest.lines().any(|l| l.trim_start().starts_with(r#"svg-text = ["svg", "rune-svg/text"]"#)),
        "feature `svg-text` must be declared in crates/rune-image/Cargo.toml"
    );
    assert!(
        !default_line.contains(r#""jpeg-encode""#),
        "feature `jpeg-encode` must remain opt-in and off by default: {default_line}"
    );
    assert!(
        manifest.lines().any(|l| l.trim_start().starts_with("jpeg-encode = []")),
        "feature `jpeg-encode = []` must be declared in crates/rune-image/Cargo.toml"
    );
    let jpeg_line = manifest
        .lines()
        .find(|l| l.trim_start().starts_with("jpeg = ["))
        .expect("jpeg feature line");
    assert!(
        !jpeg_line.contains("jpeg-encode"),
        "feature `jpeg` decode must not imply `jpeg-encode`: {jpeg_line}"
    );
    assert!(
        default_line.contains(r#""runtime""#),
        "feature `runtime` must remain enabled in rune-image default: {default_line}"
    );
    assert!(
        manifest.lines().any(|l| l.trim_start().starts_with("runtime = []")),
        "feature `runtime = []` must be declared in crates/rune-image/Cargo.toml"
    );
    for feat in [
        "animated",
        "avif",
        "bmp",
        "exr",
        "gif",
        "heif",
        "ico",
        "jpeg",
        "json",
        "jxl",
        "lottie",
        "pdf-preview",
        "png",
        "svg",
        "test-hooks",
        "web-browser",
        "webm",
        "webp",
    ] {
        let line = manifest
            .lines()
            .find(|l| l.trim_start().starts_with(&format!("{feat} = [")))
            .unwrap_or_else(|| panic!("missing feature `{feat}`"));
        assert!(
            line.contains(r#""runtime""#),
            "feature `{feat}` must imply `runtime`: {line}"
        );
    }
    assert!(
        default_line.contains(r#""animated""#),
        "feature `animated` must remain enabled in rune-image default: {default_line}"
    );
    assert!(
        manifest
            .lines()
            .any(|l| l.trim_start().starts_with(r#"animated = ["runtime"]"#)),
        "feature `animated = [\"runtime\"]` must be declared in crates/rune-image/Cargo.toml"
    );
    assert!(
        default_line.contains(r#""lottie""#),
        "feature `lottie` must remain enabled in rune-image default: {default_line}"
    );
    assert!(
        manifest
            .lines()
            .any(|l| l.trim_start().starts_with(r#"lottie = ["runtime", "json"]"#)),
        "feature `lottie = [\"runtime\", \"json\"]` must be declared in crates/rune-image/Cargo.toml"
    );
}

#[cfg(feature = "png")]
#[test]
fn encode_png_rgba8_roundtrips_straight_alpha_when_png_enabled() {
    let rgba = [255u8, 0, 128, 255, 200, 150, 50, 0];
    let png = crate::encode_png_rgba8(2, 1, &rgba).expect("encode PNG RGBA8");
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    let decoded = crate::png_rgba8(&png).expect("decode PNG RGBA8");
    assert_eq!(decoded.dimensions(), (2, 1));
    assert_eq!(decoded.into_raw(), rgba);
}

#[cfg(feature = "png")]
#[test]
fn png_rgba8_with_options_skips_cicp_even_without_icc_feature() {
    let raw = [200u8, 120, 60, 255, 200, 120, 60, 0];
    let opts = rune_codecs::png::EncodeOptions {
        cicp: Some(rune_codecs::png::Cicp {
            color_primaries: 12,
            transfer_characteristics: 13,
            matrix_coefficients: 0,
            video_full_range: true,
        }),
        ..rune_codecs::png::EncodeOptions::default()
    };
    let cicp_p3_png = rune_codecs::png::encode_rgba8_with_options(2, 1, &raw, &opts)
        .expect("encode Display P3 cICP PNG");

    let converted = crate::png_rgba8_with_options(&cicp_p3_png, crate::PngDecodeOptions::new())
        .expect("default cICP decode");
    assert_eq!(converted.as_raw(), &[213, 115, 42, 255, 213, 115, 42, 0]);

    let preserved = crate::png_rgba8_with_options(
        &cicp_p3_png,
        crate::PngDecodeOptions::new().with_color_space_conversion(crate::ColorSpaceConversion::None),
    )
    .expect("preserve cICP decode");
    assert_eq!(preserved.as_raw(), &raw);
}

#[cfg(feature = "png")]
#[test]
fn png_rgba8_with_options_combines_limits_and_color_space_opt_out() {
    let raw: Vec<u8> = [
        [200u8, 120, 60, 255],
        [200, 120, 60, 128],
        [200, 120, 60, 64],
        [200, 120, 60, 0],
        [30, 200, 220, 200],
        [240, 40, 90, 17],
        [10, 250, 100, 254],
        [180, 90, 45, 1],
    ]
    .into_iter()
    .flatten()
    .collect();
    let untagged_png = crate::encode_png_rgba8(4, 2, &raw).expect("encode untagged 4x2 PNG");
    let enc_opts = rune_codecs::png::EncodeOptions {
        cicp: Some(rune_codecs::png::Cicp {
            color_primaries: 12,
            transfer_characteristics: 13,
            matrix_coefficients: 0,
            video_full_range: true,
        }),
        ..rune_codecs::png::EncodeOptions::default()
    };
    let cicp_p3_png = rune_codecs::png::encode_rgba8_with_options(4, 2, &raw, &enc_opts)
        .expect("encode Display P3 cICP 4x2 PNG");

    assert_eq!(crate::PngDecodeOptions::new().limits(), None);
    assert_eq!(crate::PngDecodeOptions::default().limits(), None);

    let exact = crate::ImageLimits::new()
        .with_max_side(4)
        .with_max_pixels(8)
        .with_max_alloc(32)
        .with_max_encoded_bytes(cicp_p3_png.len() as u64);
    let preserve_exact = crate::PngDecodeOptions::new()
        .with_color_space_conversion(crate::ColorSpaceConversion::None)
        .with_limits(exact);
    assert_eq!(preserve_exact.limits(), Some(exact));
    assert_eq!(preserve_exact.color_space_conversion(), crate::ColorSpaceConversion::None);

    // Generous/exact budget preserves straight-alpha Display P3 bytes identically to untagged PNG.
    let untagged = crate::png_rgba8(&untagged_png).expect("decode untagged PNG");
    let preserved = crate::png_rgba8_with_options(&cicp_p3_png, preserve_exact)
        .expect("decode Display P3 PNG with exact limits and no conversion");
    assert_eq!(preserved, untagged);
    assert_eq!(preserved.as_raw(), raw.as_slice());

    // Default conversion stays intact when limits are supplied via PngDecodeOptions.
    let converted = crate::png_rgba8_with_options(
        &cicp_p3_png,
        crate::PngDecodeOptions::new().with_limits(exact),
    )
    .expect("decode Display P3 PNG with exact limits and default conversion");
    assert_eq!(converted, crate::png_rgba8(&cicp_p3_png).expect("default png_rgba8"));
    assert_ne!(converted.as_raw(), raw.as_slice());

    // Tighter side, pixel, allocation, and encoded-byte budgets reject instead of resizing.
    for tight in [
        exact.with_max_side(3),
        exact.with_max_pixels(7),
        exact.with_max_alloc(31),
    ] {
        let err = crate::png_rgba8_with_options(&cicp_p3_png, preserve_exact.with_limits(tight))
            .expect_err("over-budget PNG must be rejected in preserve mode");
        assert!(err.0.contains("budget"), "unexpected budget error: {err}");
    }
    let err_enc = crate::png_rgba8_with_options(
        &cicp_p3_png,
        preserve_exact.with_limits(exact.with_max_encoded_bytes((cicp_p3_png.len() - 1) as u64)),
    )
    .expect_err("PNG exceeding max_encoded_bytes must be rejected in preserve mode");
    assert!(err_enc.0.contains("byte limit"), "unexpected encoded limit error: {err_enc}");

    // CRC validation stays active under combined options.
    let mut bad_crc = cicp_p3_png.clone();
    *bad_crc.last_mut().expect("non-empty PNG") ^= 0xff;
    assert!(
        crate::png_rgba8_with_options(&bad_crc, preserve_exact).is_err(),
        "corrupted PNG CRC must still fail under combined options"
    );

    // Unset limits keep png_rgba8's default behaviour on wide strips; explicit ImageLimits retain
    // Rune's hard MAX_SIDE ceiling even when callers request larger output or source limits.
    let wide_raw = [200u8, 120, 60, 128].repeat(8193);
    let wide_png = crate::encode_png_rgba8(8193, 1, &wide_raw).expect("encode 8193x1 PNG");
    let preserve_default = crate::PngDecodeOptions::new()
        .with_color_space_conversion(crate::ColorSpaceConversion::None);
    assert_eq!(
        crate::png_rgba8_with_options(&wide_png, preserve_default)
            .expect("default options keep 8193x1 strip")
            .dimensions(),
        (8193, 1)
    );
    let maxed = crate::ImageLimits::new()
        .with_max_side(u32::MAX)
        .with_max_pixels(u64::MAX)
        .with_max_alloc(u64::MAX)
        .with_max_source_side(16_384);
    assert!(
        crate::png_rgba8_with_options(&wide_png, preserve_default.with_limits(maxed)).is_err(),
        "caller cannot lift ImageLimits hard ceiling via PngDecodeOptions::with_limits"
    );
}

#[cfg(not(feature = "png"))]
#[test]
fn disabled_png_encode_reports_feature_name() {
    let err = crate::encode_png_rgba8(1, 1, &[0, 0, 0, 255])
        .expect_err("encode_png_rgba8 must fail when `png` is disabled");
    assert!(
        err.0.contains("`png`"),
        "expected `png` in error: {err}"
    );
}

#[cfg(not(feature = "jpeg-encode"))]
#[test]
fn disabled_jpeg_encode_reports_feature_name() {
    let err = crate::encode_jpeg_rgb8(1, 1, &[0, 0, 0], 85)
        .expect_err("encode_jpeg_rgb8 must fail when `jpeg-encode` is disabled");
    assert!(
        err.0.contains("`jpeg-encode`"),
        "expected `jpeg-encode` in error: {err}"
    );
}

#[cfg(all(feature = "svg", not(feature = "svg-text")))]
#[test]
fn svg_rgba_with_options_gates_text_fonts_behind_svg_text_feature() {
    let vector_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="#00ff00"/></svg>"##;

    // Vector-only options (and whitespace-only fallback_family) succeed without `svg-text`.
    let (w, h, rgba) =
        crate::svg_rgba_with_options(vector_svg, &crate::SvgRasterOptions::new(16))
            .expect("vector-only svg_rgba_with_options must succeed without `svg-text`");
    assert_eq!((w, h), (16, 16));
    assert!(rgba.chunks_exact(4).any(|px| px[1] > 200 && px[3] == 255));

    let ws_opts = crate::SvgRasterOptions::new(16).fallback_family("   ");
    assert!(
        crate::svg_rgba_with_options(vector_svg, &ws_opts).is_ok(),
        "whitespace-only fallback_family is ignored and stays on the vector path"
    );

    // Supplying font bytes or a non-empty fallback family fails with an error naming `svg-text`.
    let font_err = crate::svg_rgba_with_options(
        vector_svg,
        &crate::SvgRasterOptions::new(16).font_bytes(&b"dummy-font"[..]),
    )
    .expect_err("font_bytes must require `svg-text`");
    assert!(
        font_err.0.contains("`svg-text`"),
        "expected `svg-text` in font_bytes error: {font_err}"
    );

    let fallback_err = crate::svg_rgba_with_options(
        vector_svg,
        &crate::SvgRasterOptions::new(16).fallback_family("SlideSans"),
    )
    .expect_err("fallback_family must require `svg-text`");
    assert!(
        fallback_err.0.contains("`svg-text`"),
        "expected `svg-text` in fallback_family error: {fallback_err}"
    );

    crate::ImageCache::set_default_svg_fonts(&crate::SvgRasterOptions::new(0))
        .expect("clearing default SVG fonts succeeds without `svg-text`");
    let cache_font_err = crate::ImageCache::set_default_svg_fonts(
        &crate::SvgRasterOptions::new(0).font_bytes(&b"dummy-font"[..]),
    )
    .expect_err("set_default_svg_fonts must require `svg-text`");
    assert!(cache_font_err.0.contains("`svg-text`"));
    let cache_fb_err = crate::ImageCache::set_default_svg_fonts(
        &crate::SvgRasterOptions::new(0).fallback_family("SlideSans"),
    )
    .expect_err("set_default_svg_fonts fallback must require `svg-text`");
    assert!(cache_fb_err.0.contains("`svg-text`"));
}

#[cfg(not(feature = "svg"))]
#[test]
fn svg_rgba_with_options_reports_svg_feature_when_svg_is_disabled() {
    let vector_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="#00ff00"/></svg>"##;
    let err = crate::svg_rgba_with_options(vector_svg, &crate::SvgRasterOptions::new(16))
        .expect_err("svg_rgba_with_options must fail when `svg` is disabled");
    assert!(err.0.contains("`svg`"), "expected `svg` in error: {err}");
    let cache_err = crate::ImageCache::set_default_svg_fonts(&crate::SvgRasterOptions::new(0))
        .expect_err("set_default_svg_fonts must fail when `svg` is disabled");
    assert!(cache_err.0.contains("`svg`"), "expected `svg` in error: {cache_err}");
}
#[test]
fn web_browser_feature_gates_manifest_deps_and_js_snippets() {
    let manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .expect("read crates/rune-image/Cargo.toml");
    let default_line = manifest
        .lines()
        .find(|l| l.trim_start().starts_with("default = ["))
        .expect("default feature line");
    assert!(
        default_line.contains(r#""web-browser""#),
        "feature `web-browser` must be enabled by default in rune-image: {default_line}"
    );
    assert!(
        manifest.lines().any(|l| {
            l.trim_start()
                .starts_with(r#"web-browser = ["runtime", "dep:js-sys", "dep:wasm-bindgen"]"#)
        }),
        "feature `web-browser` must gate optional browser wasm deps in crates/rune-image/Cargo.toml"
    );
    let browser_section = manifest
        .split(r#"[target.'cfg(all(target_arch = "wasm32", target_os = "unknown"))'.dependencies]"#)
        .nth(1)
        .expect("wasm32-unknown-unknown dependencies section")
        .split("\n[")
        .next()
        .unwrap_or("");
    for dep in ["js-sys = {", "wasm-bindgen = {"] {
        let line = browser_section
            .lines()
            .find(|l| l.trim_start().starts_with(dep))
            .unwrap_or_else(|| panic!("missing wasm32 dependency `{dep}`"));
        assert!(
            line.contains("optional = true"),
            "wasm32 dependency `{dep}` must be optional: {line}"
        );
    }

    fn collect_rs(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("read dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                collect_rs(&path, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if name != "tests.rs" && !name.ends_with("_tests.rs") {
                    out.push(path);
                }
            }
        }
    }

    let src_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs(&src_root, &mut files);
    let mut module_sites = Vec::new();
    for path in files {
        let src = std::fs::read_to_string(&path).expect("read rs");
        assert!(
            !src.contains("inline_js"),
            "{} must not use wasm-bindgen inline_js",
            path.display()
        );
        let lines: Vec<&str> = src.lines().collect();
        for (i, line) in lines.iter().enumerate() {
            if line.contains("wasm_bindgen(module =") {
                let prev = i.checked_sub(1).and_then(|idx| lines.get(idx)).copied().unwrap_or("");
                assert!(
                    prev.contains(r#"feature = "web-browser""#),
                    "{}:{} must be guarded by `feature = \"web-browser\"`, found: {prev}",
                    path.display(),
                    i + 1
                );
                let rel = path.strip_prefix(&src_root).unwrap().to_string_lossy().replace('\\', "/");
                module_sites.push(rel);
            }
        }
    }
    module_sites.sort();
    assert_eq!(module_sites, vec!["from_url.rs", "persistent/web.rs", "svg/header.rs", "transform/web.rs"]);
}

#[cfg(all(feature = "runtime", not(feature = "web-browser")))]
#[test]
fn browser_decodes_is_false_without_web_browser_feature() {
    assert!(!crate::browser_decodes(&[0xff, 0xd8, 0xff, 0xe0]));
    assert!(!crate::browser_decodes(b"\x89PNG\r\n\x1a\n"));
    assert!(!crate::browser_decodes(b"RIFF\x00\x00\x00\x00WEBP"));
    assert!(!crate::browser_decodes(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"));
}

#[cfg(not(feature = "runtime"))]
#[test]
fn runtime_disabled_stubs_preserve_pixels_urls_and_font_file() {
    let cache = crate::ImageCache::new(std::sync::Arc::new(|| {}));
    let img = cache.load(b"png".as_slice());
    assert!(img.is_ready());
    assert!(img.error().is_some());
    assert!(img.wait().is_err());
    assert_eq!(img.pixels().size(), (0, 0));

    // In-memory Pixels storage and clone-shared updates stay intact.
    let pixels = crate::Pixels::new();
    let cloned = pixels.clone();
    assert_eq!(pixels.size(), (0, 0));
    pixels.set(2, 1, vec![10, 20, 30, 255, 40, 50, 60, 128]);
    assert_eq!(cloned.size(), (2, 1));
    assert_eq!(cloned.to_rgba(), Some((2, 1, vec![10, 20, 30, 255, 40, 50, 60, 128])));
    let from = crate::Pixels::from_rgba(1, 1, vec![1, 2, 3, 4]);
    assert_eq!(from.with_rgba(|w, h, b| (w, h, b.to_vec())), Some((1, 1, vec![1, 2, 3, 4])));
    from.update_rects(1, 1, &[9, 8, 7, 6], &[[0, 0, 1, 1]]);
    assert_eq!(from.rgba(), vec![9, 8, 7, 6]);
    assert_eq!(from.replace(1, 1, vec![5, 5, 5, 5]), vec![9, 8, 7, 6]);

    // URL and srcset metadata remain available for static/web exports.
    let url_img = cache.url("https://example.com/a.avif", 100.0, 1.0);
    assert_eq!(url_img.pixels().source_url(), Some("https://example.com/a.avif"));
    assert_eq!(url_img.pixels().source_set(), None);
    let set_img = cache.url_set(
        &[("https://example.com/a-640.avif", 640), ("https://example.com/a-320.avif", 320)],
        200.0,
        2.0,
    );
    assert_eq!(set_img.pixels().source_url(), Some("https://example.com/a-640.avif"));
    assert_eq!(
        set_img.pixels().source_set(),
        Some("https://example.com/a-320.avif 320w, https://example.com/a-640.avif 640w")
    );
    let file_img = cache.file("assets/logo.png", 32.0, 2.0);
    assert_eq!(file_img.pixels().source_url(), Some("assets/logo.png"));

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        let manifest_path = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
        let bytes = crate::font_file(manifest_path).expect("font_file reads local regular file");
        assert!(bytes.starts_with(b"[package]"));
        assert!(crate::font_file("https://example.com/font.ttf").is_err());
    }

    assert!(!crate::gpu_budget_active());
    assert!(!crate::heif_available());
    assert!(!crate::avif_sequences_available());
    assert!(!crate::heif_sequences_available());
    assert!(!crate::webm_available());
    assert!(!crate::webm_release());
    assert!(crate::downsample_rgba(1, 1, &[0; 4], 1, 1).is_err());
    assert!(crate::probe_raster(b"", crate::ImageLimits::new()).is_err());
    let _ = (crate::CropRect::new(0, 0, 1, 1), crate::EncodeFormat::jpeg(80));
    let mut atlas = crate::pixels::ImageAtlas::default();
    assert!(atlas.pages.is_empty());
    assert_eq!(atlas.place(&from, [1.0, 1.0]), None);
    assert!(atlas.all_shown_current());
    assert!(atlas.dirty_images().is_none());
    assert!(!atlas.clear());
}

#[cfg(all(feature = "runtime", not(feature = "lottie")))]
#[test]
fn lottie_disabled_stub_reports_feature_name() {
    let cache = crate::LottieCache::new(std::sync::Arc::new(|| {}));
    assert!(cache.is_empty());
    assert_eq!(cache.len(), 0);
    assert_eq!(cache.cached_bytes(), 0);
    let handle = cache.load(b"{}".as_slice());
    assert!(handle.is_ready());
    assert!(!handle.is_pending());
    let err = handle.wait().expect_err("Lottie load must fail when `lottie` is disabled");
    assert!(err.to_string().contains("`lottie`"), "expected `lottie` in error: {err}");
}

#[cfg(all(feature = "runtime", not(feature = "avif")))]
#[test]
fn disabled_avif_codec_reports_feature_name() {
    let avif = b"\x00\x00\x00\x10ftypavif\x00\x00\x00\x00";
    let err = crate::decode(avif).err().expect("AVIF should fail without `avif`");
    assert!(err.0.contains("`avif`"), "expected `avif` in error: {err}");
    let cover_err = crate::raster_rgba_cover(avif, 16, crate::ImageLimits::new())
        .expect_err("cover AVIF should fail without `avif`");
    assert!(cover_err.0.contains("`avif`"), "expected `avif` in cover error: {cover_err}");
    let contain_err = crate::raster_rgba_contain(avif, 16, 16, crate::ImageLimits::new())
        .expect_err("contain AVIF should fail without `avif`");
    assert!(contain_err.0.contains("`avif`"), "expected `avif` in contain error: {contain_err}");
}
