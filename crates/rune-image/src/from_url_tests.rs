use super::*;
use std::sync::Arc;

#[test]
fn fetched_pixels_land_as_mips_and_oversized_or_short_ones_fail_naming_the_url() {
    let decoded = land("a.webp", Fetched::Rgba(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255]), 1).unwrap();
    assert_eq!((decoded.mips[0].width, decoded.mips[0].height), (2, 1));
    assert_eq!(decoded.mips.len(), 2);
    let side = MAX_SIDE + 1;
    let huge = land("huge.avif", Fetched::Rgba(side, 1, vec![0; side as usize * 4]), 1).err().unwrap();
    assert!(huge.0.starts_with("huge.avif: "), "{huge}");
    assert!(land("short.png", Fetched::Rgba(2, 2, vec![0; 4]), 1).is_err(), "byte length must match the size");
}

#[cfg(feature = "svg")]
#[test]
fn fetched_svg_rasterizes_at_the_requested_size() {
    const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="8"><rect width="16" height="8" fill="#fff"/></svg>"##;
    let decoded = land("mark.svg", Fetched::Svg(SVG.to_vec()), 48).unwrap();
    assert_eq!((decoded.mips[0].width, decoded.mips[0].height), (48, 24));
    assert_eq!(decoded.intrinsic, Some([16.0, 8.0]));
    assert!(land("bad.svg", Fetched::Svg(b"<svg".to_vec()), 48).err().unwrap().0.starts_with("bad.svg: "));
}

#[test]
fn land_scaled_downsamples_fetched_rasters_only_when_requested_and_never_upscales() {
    let full = vec![200u8; 128 * 64 * 4];
    let unscaled = land_scaled("photo.webp", Fetched::Rgba(128, 64, full.clone()), 16, None).unwrap();
    assert_eq!((unscaled.mips[0].width, unscaled.mips[0].height), (128, 64));

    let scaled = land_scaled("photo.webp", Fetched::Rgba(128, 64, full), 32, Some(32)).unwrap();
    assert_eq!((scaled.mips[0].width, scaled.mips[0].height), (32, 16));
    assert_eq!(scaled.intrinsic, None);

    let small = land_scaled("dot.webp", Fetched::Rgba(16, 8, vec![255; 16 * 8 * 4]), 64, Some(64)).unwrap();
    assert_eq!((small.mips[0].width, small.mips[0].height), (16, 8), "never upscales");

    let bad = land_scaled("short.webp", Fetched::Rgba(4, 4, vec![0; 4]), 2, Some(2)).err().unwrap();
    assert!(bad.0.starts_with("short.webp: "), "{bad}");
}

#[test]
fn native_urls_name_files_and_refuse_the_network() {
    assert_eq!(file_path("assets/logo.png").unwrap(), std::path::PathBuf::from("assets/logo.png"));
    #[cfg(not(windows))]
    {
        assert_eq!(file_path("file:///tmp/a%20b.png").unwrap(), std::path::PathBuf::from("/tmp/a b.png"));
        assert_eq!(file_path("FILE://localhost/tmp/x.png").unwrap(), std::path::PathBuf::from("/tmp/x.png"));
    }
    assert_eq!(file_path(r"C:\art\x.png").unwrap(), std::path::PathBuf::from(r"C:\art\x.png"), "a drive letter isn't a scheme");
    for url in [
        "https://example.com/a.png",
        "data:image/png;base64,AAAA",
        "file:relative.png",
        "file:///bad%zz.png",
        r"\\host\share\a.png",
        "file:////host/share/a.png",
        r"\\.\NUL",
        r"\\?\C:\a.png",
    ] {
        assert!(file_path(url).is_err(), "{url}");
    }
}

#[test]
fn the_cache_loads_a_url_once_and_wakes_when_it_lands() {
    let dir = std::env::temp_dir().join(format!("rune-image-url-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("dot.png");
    std::fs::write(&path, crate::test_fixtures::encode_png_solid(3, 2, [10, 20, 30, 255])).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let cache = ImageCache::new(Arc::new(move || { tx.send(()).ok(); }));
    let by_path = cache.url(path.to_str().unwrap(), 16.0, 2.0);
    assert!(Arc::ptr_eq(by_path.state(), cache.url(path.to_str().unwrap(), 16.0, 2.0).state()), "one handle per URL, size and scale");
    rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    assert_eq!(by_path.size(), Some([3, 2]));
    #[cfg(not(windows))]
    assert_eq!(cache.url(&format!("file://{}", path.display()), 16.0, 2.0).wait(), Ok([3, 2]));
    let remote = cache.url("https://example.com/dot.png", 16.0, 2.0);
    assert!(remote.wait().unwrap_err().0.contains("ImageCache::load"));
    assert_eq!(remote.pixels().source_url(), Some("https://example.com/dot.png"), "the URL stays readable for a page export");
    assert_eq!(cache.rgba(1, 1, vec![0; 4]).pixels().source_url(), None);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_source_set_loads_the_narrowest_wide_enough_and_keeps_every_size() {
    let cache = ImageCache::new(Arc::new(|| {}));
    let sources = [("https://example.com/a-1280.avif", 1280), ("https://example.com/a-640.avif", 640)];
    let phone = cache.url_set(&sources, 300.0, 2.0);
    assert_eq!(phone.pixels().source_url(), Some("https://example.com/a-640.avif"));
    assert_eq!(phone.pixels().source_set(), Some("https://example.com/a-640.avif 640w, https://example.com/a-1280.avif 1280w"));
    assert!(Arc::ptr_eq(phone.state(), cache.url_set(&sources, 310.0, 2.0).state()), "one handle per chosen file");
    assert_eq!(cache.url_set(&sources, 400.0, 2.0).pixels().source_url(), Some("https://example.com/a-1280.avif"));
    assert_eq!(cache.url_set(&sources, 900.0, 2.0).pixels().source_url(), Some("https://example.com/a-1280.avif"), "the widest when none is wide enough");
    assert_eq!(cache.url("https://example.com/a-640.avif", 300.0, 2.0).pixels().source_set(), None);
}

#[test]
fn manifest_gates_wasm_png_and_moxcms_behind_default_on_png_feature() {
    let image_manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .expect("read crates/rune-image/Cargo.toml");
    let image_default = feature_list(&image_manifest, "default")
        .expect("rune-image manifest must declare a default feature");
    assert!(
        image_default.contains(&"png")
            && image_default.contains(&"icc")
            && image_default.contains(&"svg"),
        "rune-image must enable png, icc, and svg by default, got {image_default:?}"
    );
    assert!(
        image_manifest.contains(r#"png = ["runtime", "dep:rune-codecs"]"#),
        "rune-image png feature must wire directly to dep:rune-codecs without dep:png or dep:image"
    );
    assert!(
        image_manifest.contains("icc = []"),
        "rune-image icc feature must use first-party pure-Rust ICC engine without external deps"
    );
    assert!(
        !image_manifest.lines().any(|l| l.trim_start().starts_with("moxcms =")),
        "rune-image must not depend on moxcms"
    );
    assert!(
        !image_manifest.lines().any(|l| l.trim_start().starts_with("image =")),
        "rune-image must not depend on the image crate"
    );
    assert!(
        image_manifest.contains(r#"exr = ["runtime", "dep:rune-exr"]"#),
        "rune-image exr feature must wire directly to dep:rune-exr"
    );
    assert!(
        image_manifest.contains(r#"jpeg = ["runtime", "dep:rune-jpeg"]"#),
        "rune-image jpeg feature must wire directly to dep:rune-jpeg"
    );
    assert!(
        image_manifest.contains(r#"webp = ["runtime", "dep:rune-webp"]"#),
        "rune-image webp feature must wire directly to dep:rune-webp"
    );
    for dep in ["rune-jpeg", "rune-webp", "rune-exr"] {
        assert!(
            image_manifest.contains(&format!(
                "{dep} = {{ workspace = true, default-features = false, optional = true }}"
            )),
            "rune-image {dep} dependency must be optional and no_std"
        );
    }
    assert!(
        image_manifest.contains(r#"rune-codecs = { workspace = true, default-features = false, optional = true }"#),
        "rune-image rune-codecs dependency must be optional and no_std"
    );
    assert!(
        !image_manifest.lines().any(|l| l.trim_start().starts_with("png = {")),
        "rune-image must not depend on the external png crate"
    );

    let rune_manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../rune/Cargo.toml"))
        .expect("read crates/rune/Cargo.toml");
    let png_feature = feature_list(&rune_manifest, "png").expect("rune manifest must declare a png feature");
    for forwarded in ["rune-image/png", "rune-text/png", "rune-transfer/png", "dep:rune-codecs"] {
        assert!(
            png_feature.contains(&forwarded),
            "rune png feature must forward {forwarded}, got {png_feature:?}"
        );
    }
    assert!(
        !png_feature.contains(&"dep:png"),
        "rune png feature must not pull in dep:png, got {png_feature:?}"
    );
    assert!(
        !png_feature.contains(&"dep:image"),
        "rune png feature must not pull in dep:image, got {png_feature:?}"
    );
    assert!(
        rune_manifest.contains(r#"rune-codecs = { workspace = true, default-features = false, optional = true }"#),
        "rune rune-codecs dependency must be optional and no_std"
    );
    assert!(
        !rune_manifest.lines().any(|l| l.trim_start().starts_with("png = {")),
        "rune must not depend on the external png crate"
    );

    let image_jxl = feature_list(&image_manifest, "jxl").expect("rune-image manifest must declare a jxl feature");
    assert_eq!(image_jxl, vec!["runtime", "icc", "dep:jxl-oxide"]);
    let rune_jxl = feature_list(&rune_manifest, "jxl").expect("rune manifest must declare a jxl feature");
    assert_eq!(rune_jxl, vec!["rune-image?/jxl"]);
}

fn feature_list<'a>(manifest: &'a str, feature: &str) -> Option<Vec<&'a str>> {
    manifest.lines().find_map(|line| {
        let entries = line.strip_prefix(feature)?.strip_prefix(" = [")?.strip_suffix(']')?;
        Some(
            entries
                .split(',')
                .map(|entry| entry.trim().trim_matches('"'))
                .filter(|entry| !entry.is_empty())
                .collect(),
        )
    })
}

fn riff_webp_test(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut body = b"WEBP".to_vec();
    for &(fourcc, payload) in chunks {
        body.extend_from_slice(fourcc);
        body.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        body.extend_from_slice(payload);
        if payload.len() & 1 == 1 {
            body.push(0);
        }
    }
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn png_with_actl(num_frames: u32) -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let push_chunk = |out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]| {
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out.extend_from_slice(&0u32.to_be_bytes());
    };
    push_chunk(&mut out, b"IHDR", &[0; 13]);
    let mut actl = Vec::with_capacity(8);
    actl.extend_from_slice(&num_frames.to_be_bytes());
    actl.extend_from_slice(&0u32.to_be_bytes());
    push_chunk(&mut out, b"acTL", &actl);
    push_chunk(&mut out, b"IDAT", &[]);
    push_chunk(&mut out, b"IEND", &[]);
    out
}

#[test]
fn animated_mime_sniffs_gif_animated_webp_and_apng_only() {
    use crate::animated::web::animated_mime;

    assert_eq!(animated_mime(b"GIF87a\x02\x00\x02\x00"), Some("image/gif"));
    assert_eq!(animated_mime(b"GIF89a\x02\x00\x02\x00"), Some("image/gif"));

    let mut vp8x_anim = [0u8; 10];
    vp8x_anim[0] = 0x02; // Animation flag
    assert_eq!(animated_mime(&riff_webp_test(&[(b"VP8X", &vp8x_anim)])), Some("image/webp"));

    let mut vp8x_still = [0u8; 10];
    vp8x_still[0] = 0x10; // Alpha flag only, no Animation flag
    assert_eq!(animated_mime(&riff_webp_test(&[(b"VP8X", &vp8x_still)])), None);
    assert_eq!(animated_mime(&riff_webp_test(&[(b"VP8L", &[0x2f, 0, 0, 0, 0])])), None);

    assert_eq!(animated_mime(&png_with_actl(2)), Some("image/png"));
    assert_eq!(animated_mime(&png_with_actl(1)), None);

    let still_png = crate::test_fixtures::encode_png_solid(2, 2, [255, 0, 0, 255]);
    assert_eq!(animated_mime(&still_png), None);

    assert_eq!(animated_mime(b"\x00\x00\x00\x14ftypavis\x00\x00\x00\x00avis"), Some("image/avif"));
    assert_eq!(animated_mime(b"\x00\x00\x00\x18ftypavif\x00\x00\x00\x00avifavis"), Some("image/avif"));
    assert_eq!(animated_mime(b"\x00\x00\x00\x14ftypavif\x00\x00\x00\x00avif"), None); // still AVIF

    // Non-animated / browser first-frame-only formats must skip ImageDecoder.
    assert_eq!(animated_mime(&[0xff, 0xd8, 0xff, 0xe0]), None); // JPEG
    assert_eq!(animated_mime(b"BM\x00\x00\x00\x00"), None); // BMP
    assert_eq!(animated_mime(&[0xff, 0x0a, 0x00]), None); // JPEG XL
    assert_eq!(animated_mime(b""), None);
}

#[test]
fn plays_from_repetition_count_matches_webcodecs_spec() {
    use crate::animated::web::plays_from_repetition_count;

    assert_eq!(plays_from_repetition_count(f64::INFINITY), None);
    assert_eq!(plays_from_repetition_count(f64::NAN), None);
    assert_eq!(plays_from_repetition_count(-1.0), None);
    assert_eq!(plays_from_repetition_count(0.0), Some(1));
    assert_eq!(plays_from_repetition_count(1.0), Some(2));
    assert_eq!(plays_from_repetition_count(4.0), Some(5));
    assert_eq!(plays_from_repetition_count(f64::from(u32::MAX)), Some(u32::MAX));
    assert_eq!(plays_from_repetition_count(1e20), Some(u32::MAX));
}

#[test]
fn browser_animation_builder_drives_atlas_playback_timing_and_loop_counts() {
    use crate::ImageLimits;
    use crate::animated::web::{BrowserAnimationBuilder, BrowserFrameStep};
    use crate::pixels::{ImageAtlas, Pixels};

    let solid = |rgba: [u8; 4]| mip_chain(4, 4, &rgba.repeat(16)).unwrap().mips;
    let frame0_bytes: usize = solid([255, 0, 0, 255]).materialized_bytes();

    // Infinite loop: frame 0 has 10 ms delay (clamped to 100 ms), frame 1 has 250 ms delay.
    let mut builder = BrowserAnimationBuilder::new(2, f64::INFINITY, ImageLimits::new(), None);
    assert_eq!(builder.check_frame(4, 4).unwrap(), BrowserFrameStep::Continue);
    assert_eq!(builder.push_frame(10_000.0, solid([255, 0, 0, 255])), BrowserFrameStep::Continue);
    assert_eq!(builder.check_frame(4, 4).unwrap(), BrowserFrameStep::Continue);
    assert_eq!(builder.push_frame(250_000.0, solid([0, 0, 255, 255])), BrowserFrameStep::Continue);

    let decoded = Arc::new(builder.finish().expect("2-frame animation"));
    assert!(decoded.motion.is_some(), "2-frame browser animation must report animated");
    assert_eq!(decoded.decoded_bytes(), frame0_bytes * 2);

    let pixels = Pixels::new();
    pixels.store_mips(decoded);
    let mut atlas = ImageAtlas::default();

    let (p0, next0) = atlas.place_at(&pixels, [4.0, 4.0], Some(0.0)).unwrap();
    assert!((next0.unwrap() - 0.1).abs() < 1e-6, "10 ms delay clamps to 100 ms: {next0:?}");
    let page = &atlas.pages[p0.page];
    let px0 = &page.data()[0..4];
    assert_eq!(px0, &[255, 0, 0, 255], "t=0 draws frame 0 (red)");

    let (p1, next1) = atlas.place_at(&pixels, [4.0, 4.0], Some(0.1)).unwrap();
    assert!((next1.unwrap() - 0.35).abs() < 1e-6, "frame 1 ends at 0.35 s: {next1:?}");
    let px1 = &atlas.pages[p1.page].data()[0..4];
    assert_eq!(px1, &[0, 0, 255, 255], "t=0.1 draws frame 1 (blue)");

    let (p2, next2) = atlas.place_at(&pixels, [4.0, 4.0], Some(0.35)).unwrap();
    assert!((next2.unwrap() - 0.45).abs() < 1e-6, "infinite loop wraps back to frame 0");
    assert_eq!(&atlas.pages[p2.page].data()[0..4], &[255, 0, 0, 255]);

    // Finite repetitionCount = 0.0 plays once and stops on frame 1 with next == None.
    let mut once = BrowserAnimationBuilder::new(2, 0.0, ImageLimits::new(), None);
    assert_eq!(once.check_frame(4, 4).unwrap(), BrowserFrameStep::Continue);
    assert_eq!(once.push_frame(100_000.0, solid([255, 0, 0, 255])), BrowserFrameStep::Continue);
    assert_eq!(once.check_frame(4, 4).unwrap(), BrowserFrameStep::Continue);
    assert_eq!(once.push_frame(100_000.0, solid([0, 0, 255, 255])), BrowserFrameStep::Continue);
    let once_decoded = Arc::new(once.finish().unwrap());
    let once_pixels = Pixels::new();
    once_pixels.store_mips(once_decoded);
    let mut once_atlas = ImageAtlas::default();
    let (_, n0) = once_atlas.place_at(&once_pixels, [4.0, 4.0], Some(0.0)).unwrap();
    assert!(n0.is_some());
    let (done, n_done) = once_atlas.place_at(&once_pixels, [4.0, 4.0], Some(0.2)).unwrap();
    assert_eq!(n_done, None, "repetitionCount = 0 must stop after 1 play");
    assert_eq!(&once_atlas.pages[done.page].data()[0..4], &[0, 0, 255, 255]);
}

#[test]
fn browser_animation_builder_enforces_limits_budget_fallback_and_dimension_consistency() {
    use crate::ImageLimits;
    use crate::animated::web::{BrowserAnimationBuilder, BrowserFrameStep};

    let solid = |rgba: [u8; 4]| mip_chain(16, 8, &rgba.repeat(16 * 8)).unwrap().mips;

    // Tight max_alloc fits frame 0 (16*8*4 = 512) but not 2 frames (2 * 16*8*16/3 = 1365).
    let tight = ImageLimits::new().with_max_alloc(1024);
    let frame0_bytes: usize = solid([255, 0, 0, 255]).materialized_bytes();
    let mut capped = BrowserAnimationBuilder::new(3, f64::INFINITY, tight, None);
    assert_eq!(capped.check_frame(16, 8).unwrap(), BrowserFrameStep::Continue);
    assert_eq!(capped.push_frame(100_000.0, solid([255, 0, 0, 255])), BrowserFrameStep::FallBackToStill);
    let still = capped.finish().unwrap();
    assert!(still.motion.is_none(), "budget-capped animation must fall back to frame 0 still");
    assert_eq!(still.decoded_bytes(), frame0_bytes);

    // Oversized frame 0 fails check_frame instead of falling back.
    let tiny = ImageLimits::new().with_max_side(8);
    let mut oversized = BrowserAnimationBuilder::new(2, f64::INFINITY, tiny, None);
    assert!(oversized.check_frame(16, 8).is_err());

    // Mismatched frame 1 dimensions stops cleanly and keeps frame 0 still.
    let mut mismatch = BrowserAnimationBuilder::new(2, f64::INFINITY, ImageLimits::new(), None);
    assert_eq!(mismatch.check_frame(16, 8).unwrap(), BrowserFrameStep::Continue);
    assert_eq!(mismatch.push_frame(100_000.0, solid([255, 0, 0, 255])), BrowserFrameStep::Continue);
    assert_eq!(mismatch.check_frame(8, 8).unwrap(), BrowserFrameStep::Stop);
    assert!(mismatch.finish().unwrap().motion.is_none());

    // Downsampled animation with stream_animations_over computes budget from downsampled size.
    let scaled_limits = ImageLimits::new().with_stream_animations_over(2048);
    let mut scaled = BrowserAnimationBuilder::new(2, f64::INFINITY, scaled_limits, Some(16));
    assert_eq!(scaled.check_frame(64, 32).unwrap(), BrowserFrameStep::Continue);
    assert_eq!(scaled.push_frame(100_000.0, solid([0, 255, 0, 255])), BrowserFrameStep::Continue);
    assert_eq!(scaled.check_frame(64, 32).unwrap(), BrowserFrameStep::Continue);
    assert_eq!(scaled.push_frame(100_000.0, solid([0, 255, 0, 255])), BrowserFrameStep::Continue);
    assert!(scaled.finish().unwrap().motion.is_some());

    // first_frame_only disables browser animation on both unscaled and scaled loads, taking
    // precedence over stream_animations_over, and stops BrowserAnimationBuilder after frame 0.
    use crate::animated::web::allow_browser_animation;
    let def = ImageLimits::new();
    let stream = ImageLimits::new().with_stream_animations_over(0);
    let first = ImageLimits::new().with_first_frame_only(true);
    let both = stream.with_first_frame_only(true);
    assert!(allow_browser_animation(None, def));
    assert!(allow_browser_animation(None, stream));
    assert!(!allow_browser_animation(None, first));
    assert!(!allow_browser_animation(None, both));
    assert!(!allow_browser_animation(Some(64), def));
    assert!(allow_browser_animation(Some(64), stream));
    assert!(!allow_browser_animation(Some(64), first));
    assert!(!allow_browser_animation(Some(64), both));

    let mut first_builder = BrowserAnimationBuilder::new(3, f64::INFINITY, first, None);
    assert_eq!(first_builder.check_frame(16, 8).unwrap(), BrowserFrameStep::Continue);
    assert_eq!(
        first_builder.push_frame(100_000.0, solid([255, 0, 0, 255])),
        BrowserFrameStep::FallBackToStill,
    );
    let first_only = first_builder.finish().unwrap();
    assert!(first_only.motion.is_none());
    assert_eq!(first_only.decoded_bytes(), frame0_bytes);
}
