use std::sync::Arc;

use crate::{ImageCache, ImageLimits, MAX_ALLOC, MAX_PIXELS, MAX_SIDE};

#[test]
fn image_limits_clamps_above_global_caps_and_computes_rav1d_limit() {
    let def = ImageLimits::default();
    assert_eq!(def, ImageLimits::new());
    assert_eq!(def.max_side(), MAX_SIDE);
    assert_eq!(def.max_pixels(), MAX_PIXELS);
    assert_eq!(def.max_alloc(), MAX_ALLOC);
    assert_eq!(def.max_encoded_bytes(), MAX_ALLOC);
    assert_eq!(def.stream_animations_over(), None);
    assert!(!def.first_frame_only());
    assert!(def.mips());
    assert!(!def.gpu_only());
    assert!(def.is_default());

    let first_only = ImageLimits::new().with_first_frame_only(true);
    assert!(first_only.first_frame_only());
    assert!(!first_only.is_default());
    assert!(first_only.for_source_decode().first_frame_only());
    assert!(first_only.for_probe().first_frame_only());
    assert!(first_only.for_web_scaled_preflight().first_frame_only());
    assert_eq!(first_only.with_first_frame_only(false), def);
    assert!(first_only.with_first_frame_only(false).is_default());

    let no_mips = ImageLimits::new().with_mips(false);
    assert!(!no_mips.mips());
    assert!(!no_mips.is_default());
    assert!(!no_mips.for_source_decode().mips());
    assert!(!no_mips.for_probe().mips());
    assert!(!no_mips.for_web_scaled_preflight().mips());
    assert_eq!(no_mips.with_mips(true), def);
    assert!(no_mips.with_mips(true).is_default());

    let gpu_only = ImageLimits::new().with_gpu_only(true);
    assert!(gpu_only.gpu_only());
    assert!(!gpu_only.is_default());
    assert!(gpu_only.for_source_decode().gpu_only());
    assert!(gpu_only.for_probe().gpu_only());
    assert!(gpu_only.for_web_scaled_preflight().gpu_only());
    assert_eq!(gpu_only.with_gpu_only(false), def);
    assert!(gpu_only.with_gpu_only(false).is_default());

    let stream_zero = ImageLimits::new().with_stream_animations_over(0);
    assert_eq!(stream_zero.stream_animations_over(), Some(0));
    assert!(!stream_zero.is_default());
    assert_eq!(ImageLimits::new().with_stream_animations_over(u64::MAX).stream_animations_over(), Some(MAX_ALLOC));
    assert_eq!(def.rav1d_frame_size_limit(), Some(MAX_SIDE * MAX_SIDE));

    // Values above global caps clamp down.
    let clamped = ImageLimits::new()
        .with_max_side(u32::MAX)
        .with_max_pixels(u64::MAX)
        .with_max_alloc(u64::MAX)
        .with_max_encoded_bytes(u64::MAX);
    assert_eq!(clamped, def);

    // Effective pixel budget takes the minimum of max_pixels, max_side^2, and max_alloc / 4.
    assert_eq!(ImageLimits::new().with_max_side(100).rav1d_frame_size_limit(), Some(10_000));
    assert_eq!(ImageLimits::new().with_max_pixels(500).rav1d_frame_size_limit(), Some(500));
    assert_eq!(ImageLimits::new().with_max_alloc(1_000).rav1d_frame_size_limit(), Some(250));

    // Zero effective pixel budget returns None so 0 is never passed to rav1d (where 0 = unlimited).
    assert_eq!(ImageLimits::new().with_max_side(0).rav1d_frame_size_limit(), None);
    assert_eq!(ImageLimits::new().with_max_pixels(0).rav1d_frame_size_limit(), None);
    assert_eq!(ImageLimits::new().with_max_alloc(3).rav1d_frame_size_limit(), None);
    assert_eq!(ImageLimits::new().with_max_alloc(4).rav1d_frame_size_limit(), Some(1));
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn image_cache_load_with_limits_enforces_budgets_and_isolates_cache_keys() {
    let mut png_bytes = Vec::new();
    let img = image::RgbaImage::from_pixel(32, 16, image::Rgba([20, 40, 60, 255]));
    img.write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png).unwrap();

    let cache = ImageCache::new(Arc::new(|| {}));

    // Tighter side, pixel, and byte budgets reject before decoding.
    assert!(cache.load_with_limits(png_bytes.clone(), ImageLimits::new().with_max_side(31)).wait().is_err());
    assert!(cache.load_with_limits(png_bytes.clone(), ImageLimits::new().with_max_pixels(32 * 16 - 1)).wait().is_err());
    assert!(cache.load_with_limits(png_bytes.clone(), ImageLimits::new().with_max_alloc(32 * 16 * 4 - 1)).wait().is_err());

    // Exact budget and default load succeed on the same cache (no cross-contamination).
    let exact = ImageLimits::new().with_max_side(32).with_max_pixels(32 * 16).with_max_alloc(32 * 16 * 4);
    assert_eq!(cache.load_with_limits(png_bytes.clone(), exact).wait(), Ok([32, 16]));
    let full = cache.load(png_bytes.clone());
    let default_limited = cache.load_with_limits(png_bytes.clone(), ImageLimits::default());
    assert_eq!(full.wait(), Ok([32, 16]));
    assert_eq!(full.id(), default_limited.id(), "default ImageLimits shares cache key with load()");

    // load_scaled_with_limits rejects oversized sources and downsamples sources within budget.
    assert!(cache.load_scaled_with_limits(png_bytes.clone(), 8.0, 1.0, ImageLimits::new().with_max_pixels(100)).wait().is_err());
    assert_eq!(cache.load_scaled_with_limits(png_bytes, 8.0, 1.0, exact).wait(), Ok([8, 4]));

    // SVG also respects per-load ImageLimits.
    #[cfg(feature = "svg")]
    {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="8"><rect width="16" height="8" fill="#000"/></svg>"##;
        // Default load rasterizes SVG at 2x -> 32x16 = 512 px.
        assert!(cache.load_with_limits(&svg[..], ImageLimits::new().with_max_pixels(511)).wait().is_err());
        assert_eq!(cache.load_with_limits(&svg[..], ImageLimits::new().with_max_pixels(512)).wait(), Ok([32, 16]));
    }
}

#[test]
fn image_limits_source_limits_opt_in_commutativity_and_cache_keys() {
    let def = ImageLimits::new();
    assert_eq!(def.max_source_side(), MAX_SIDE);
    assert_eq!(def.max_source_pixels(), MAX_PIXELS);
    assert_eq!(def.max_source_alloc(), MAX_ALLOC);
    assert!(def.is_default());

    // Tightening output limits lowers inherited source limits when unset.
    let tight = ImageLimits::new().with_max_side(1024).with_max_pixels(500_000).with_max_alloc(1_000_000);
    assert_eq!(tight.max_source_side(), 1024);
    assert_eq!(tight.max_source_pixels(), 500_000);
    assert_eq!(tight.max_source_alloc(), 1_000_000);
    assert!(!tight.is_default());

    // Opt-in source limits do not raise output limits and commute with output setters.
    let a = ImageLimits::new().with_max_side(1024).with_max_source_side(16_384);
    let b = ImageLimits::new().with_max_source_side(16_384).with_max_side(1024);
    assert_eq!(a, b);
    assert_eq!(a.max_side(), 1024);
    assert_eq!(a.max_source_side(), 16_384);
    assert!(!a.is_default());

    // Setting source limits to Rune's defaults still counts as default.
    let same_as_def = ImageLimits::new()
        .with_max_source_side(MAX_SIDE)
        .with_max_source_pixels(MAX_PIXELS)
        .with_max_source_alloc(MAX_ALLOC);
    assert!(same_as_def.is_default());

    // source_fits_dimensions vs source_fits_alloc.
    let huge = ImageLimits::new()
        .with_max_source_side(20_000)
        .with_max_source_pixels(200_000_000);
    assert!(huge.source_fits_dimensions(16_000, 10_000));
    assert!(!huge.source_fits_alloc(16_000, 10_000, 4));
    assert!(huge.with_max_source_alloc(700 * 1024 * 1024).source_fits_alloc(16_000, 10_000, 4));

    // rav1d_frame_size_limit saturates at u32::MAX instead of wrapping/truncating to 0.
    let huge_src = ImageLimits::new()
        .with_max_source_side(100_000)
        .with_max_source_pixels(10_000_000_000)
        .with_max_source_alloc(u64::MAX)
        .for_source_decode();
    assert_eq!(huge_src.rav1d_frame_size_limit(), Some(u32::MAX));
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod first_frame_tests {
    use std::io::Cursor;
    use std::sync::Arc;

    use crate::{ColorGamut, ImageCache, ImageLimits};

    fn png_crc32(kind: &[u8; 4], body: &[u8]) -> u32 {
        let mut c = !0u32;
        for &b in kind.iter().chain(body.iter()) {
            c ^= u32::from(b);
            for _ in 0..8 {
                c = (c >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(c & 1));
            }
        }
        !c
    }

    fn push_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out.extend_from_slice(&png_crc32(kind, body).to_be_bytes());
    }

    fn png_chunks(data: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
        let mut out = Vec::new();
        let mut pos = 8;
        while pos + 12 <= data.len() {
            let len = u32::from_be_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
            let kind: [u8; 4] = data[pos + 4..pos + 8].try_into().unwrap();
            let body = data[pos + 8..pos + 8 + len].to_vec();
            out.push((kind, body));
            pos += 12 + len;
        }
        out
    }

    fn encode_solid_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(w, h, image::Rgba(rgba))
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    fn fctl_chunk(seq: u32, w: u32, h: u32, x: u32, y: u32) -> Vec<u8> {
        let mut b = Vec::with_capacity(26);
        b.extend_from_slice(&seq.to_be_bytes());
        b.extend_from_slice(&w.to_be_bytes());
        b.extend_from_slice(&h.to_be_bytes());
        b.extend_from_slice(&x.to_be_bytes());
        b.extend_from_slice(&y.to_be_bytes());
        b.extend_from_slice(&100u16.to_be_bytes());
        b.extend_from_slice(&1000u16.to_be_bytes());
        b.push(0); // dispose: none
        b.push(0); // blend: source
        b
    }

    fn push_fdat_from_png(out: &mut Vec<u8>, seq: &mut u32, png: &[u8]) {
        for (k, body) in png_chunks(png) {
            if k == *b"IDAT" {
                let mut fdat = Vec::with_capacity(4 + body.len());
                fdat.extend_from_slice(&seq.to_be_bytes());
                fdat.extend_from_slice(&body);
                push_png_chunk(out, b"fdAT", &fdat);
                *seq += 1;
            }
        }
    }

    fn push_riff_chunk(out: &mut Vec<u8>, kind: &[u8; 4], payload: &[u8]) {
        out.extend_from_slice(kind);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        if !payload.len().is_multiple_of(2) {
            out.push(0);
        }
    }

    fn encode_webp_vp8l_chunk(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
        use image::ImageEncoder;
        let mut still = Vec::new();
        let enc = image::codecs::webp::WebPEncoder::new_lossless(&mut still);
        enc.write_image(rgba, w, h, image::ExtendedColorType::Rgba8).unwrap();
        assert_eq!(&still[12..16], b"VP8L");
        still[12..].to_vec()
    }

    fn encode_test_gif() -> Vec<u8> {
        let mut out = Vec::new();
        let mut enc = image::codecs::gif::GifEncoder::new(&mut out);
        enc.set_repeat(image::codecs::gif::Repeat::Infinite).unwrap();
        let delay = image::Delay::from_numer_denom_ms(100, 1);
        let mut f0 = image::RgbaImage::from_pixel(16, 8, image::Rgba([0, 0, 0, 0]));
        for y in 2..6 {
            for x in 4..12 {
                f0.put_pixel(x, y, image::Rgba([255, 0, 0, 255]));
            }
        }
        let f1 = image::RgbaImage::from_pixel(16, 8, image::Rgba([0, 255, 0, 255]));
        let f2 = image::RgbaImage::from_pixel(16, 8, image::Rgba([0, 0, 255, 255]));
        enc.encode_frame(image::Frame::from_parts(f0, 0, 0, delay)).unwrap();
        enc.encode_frame(image::Frame::from_parts(f1, 0, 0, delay)).unwrap();
        enc.encode_frame(image::Frame::from_parts(f2, 0, 0, delay)).unwrap();
        drop(enc);
        out
    }

    fn encode_subrect_animated_webp() -> Vec<u8> {
        let mut body = b"WEBP".to_vec();
        let mut vp8x = [0u8; 10];
        vp8x[0] = (1 << 4) | (1 << 1); // alpha + animation
        vp8x[4..7].copy_from_slice(&3u32.to_le_bytes()[..3]); // canvas width 4
        vp8x[7..10].copy_from_slice(&3u32.to_le_bytes()[..3]); // canvas height 4
        push_riff_chunk(&mut body, b"VP8X", &vp8x);
        // Non-transparent magenta ANIM background; Rune must composite frame 0 on transparency.
        push_riff_chunk(&mut body, b"ANIM", &[255, 0, 255, 255, 0, 0]);

        // Frame 0: 2x2 green sub-rect at (2, 2) (encoded as offset / 2 = (1, 1)).
        let f0 = [0u8, 200, 0, 255].repeat(2 * 2);
        let mut anmf0 = Vec::new();
        anmf0.extend_from_slice(&1u32.to_le_bytes()[..3]);
        anmf0.extend_from_slice(&1u32.to_le_bytes()[..3]);
        anmf0.extend_from_slice(&1u32.to_le_bytes()[..3]); // w - 1 = 1
        anmf0.extend_from_slice(&1u32.to_le_bytes()[..3]); // h - 1 = 1
        anmf0.extend_from_slice(&100u32.to_le_bytes()[..3]);
        anmf0.push(0x02); // replace (no alpha blend)
        anmf0.extend_from_slice(&encode_webp_vp8l_chunk(2, 2, &f0));
        push_riff_chunk(&mut body, b"ANMF", &anmf0);

        // Frame 1: full 4x4 blue frame.
        let f1 = [0u8, 0, 255, 255].repeat(4 * 4);
        let mut anmf1 = Vec::new();
        anmf1.extend_from_slice(&[0; 6]);
        anmf1.extend_from_slice(&3u32.to_le_bytes()[..3]);
        anmf1.extend_from_slice(&3u32.to_le_bytes()[..3]);
        anmf1.extend_from_slice(&100u32.to_le_bytes()[..3]);
        anmf1.push(0x02);
        anmf1.extend_from_slice(&encode_webp_vp8l_chunk(4, 4, &f1));
        push_riff_chunk(&mut body, b"ANMF", &anmf1);

        let mut riff = b"RIFF".to_vec();
        riff.extend_from_slice(&(body.len() as u32).to_le_bytes());
        riff.extend_from_slice(&body);
        riff
    }

    fn encode_skipped_idat_subrect_apng(cicp: Option<[u8; 4]>, corrupt_frame1: bool) -> Vec<u8> {
        let fallback = encode_solid_png(8, 4, [255, 255, 0, 255]);
        let frame0 = encode_solid_png(4, 2, [0, 200, 255, 255]);
        let frame1 = encode_solid_png(8, 4, [255, 0, 255, 255]);
        let fb_chunks = png_chunks(&fallback);
        let ihdr = &fb_chunks.iter().find(|(k, _)| k == b"IHDR").unwrap().1;

        let mut apng = b"\x89PNG\r\n\x1a\n".to_vec();
        push_png_chunk(&mut apng, b"IHDR", ihdr);
        if let Some(cicp) = cicp {
            push_png_chunk(&mut apng, b"cICP", &cicp);
        }
        // 2 animation frames, infinite plays; IDAT is NOT part of the animation (no preceding fcTL).
        push_png_chunk(&mut apng, b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0]);
        for (k, body) in &fb_chunks {
            if k == b"IDAT" {
                push_png_chunk(&mut apng, b"IDAT", body);
            }
        }
        let mut seq = 0u32;
        push_png_chunk(&mut apng, b"fcTL", &fctl_chunk(seq, 4, 2, 2, 1));
        seq += 1;
        push_fdat_from_png(&mut apng, &mut seq, &frame0);
        push_png_chunk(&mut apng, b"fcTL", &fctl_chunk(seq, 8, 4, 0, 0));
        seq += 1;
        if corrupt_frame1 {
            let mut bad = seq.to_be_bytes().to_vec();
            bad.extend_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
            push_png_chunk(&mut apng, b"fdAT", &bad);
        } else {
            push_fdat_from_png(&mut apng, &mut seq, &frame1);
        }
        push_png_chunk(&mut apng, b"IEND", &[]);
        apng
    }

    #[test]
    fn first_frame_only_decodes_composited_frame_zero_and_composes_with_all_with_limits_loads() {
        let cache = ImageCache::new(Arc::new(|| {}));
        let first_only = ImageLimits::new().with_first_frame_only(true);
        let first_over_stream = ImageLimits::new()
            .with_stream_animations_over(0)
            .with_first_frame_only(true);

        // Animated GIF: full source resolution, composited frame 0, isolated cache keys,
        // precedence over stream_animations_over across load*, keyed*, scaled*, and file_scaled*.
        let gif = encode_test_gif();
        let anim_gif = cache.load(gif.clone());
        assert_eq!(anim_gif.wait(), Ok([16, 8]));
        assert!(anim_gif.is_animated());
        // Frame 0 has transparent pixels (alpha < 255), so mip 0 + straight-alpha mip 1 are built
        // eagerly (512 + 128 = 640 B); frames 1 and 2 are opaque so they keep mip 0 only (512 B
        // each) while sub-mips stay lazy until sampled.
        let gif_opaque = 16 * 8 * 4;
        let gif_initial = gif_opaque + 8 * 4 * 4;
        assert_eq!(anim_gif.decoded_bytes(), gif_initial + gif_opaque * 2);
        let gif_mip_sum: usize = (0..anim_gif.mip_count())
            .map(|l| anim_gif.with_mip(l, |_, _, b| b.len()).unwrap())
            .sum();
        assert_eq!(anim_gif.decoded_bytes(), gif_mip_sum + gif_opaque * 2);

        let still_gif = cache.load_with_limits(gif.clone(), first_only);
        assert_ne!(still_gif.id(), anim_gif.id());
        assert_eq!(still_gif.wait(), Ok([16, 8]));
        assert!(!still_gif.is_animated());
        assert_eq!(still_gif.decoded_bytes(), gif_initial);
        assert_eq!(still_gif.with_mip(2, |w, h, _| (w, h)), Some((4, 2)));
        assert_eq!(still_gif.decoded_bytes(), gif_mip_sum);
        let (gw, gh, rgba) = still_gif.to_rgba().unwrap();
        assert_eq!((gw, gh), (16, 8));
        assert_eq!(&rgba[0..4], &[0, 0, 0, 0]);
        let at_4_2 = (2 * 16 + 4) * 4;
        assert_eq!(&rgba[at_4_2..at_4_2 + 4], &[255, 0, 0, 255]);
        assert_eq!(still_gif.to_rgba(), anim_gif.to_rgba());

        // load_keyed_with_limits keeps distinct cache key and stays static.
        let key = [0x36u8; 32];
        let keyed_anim = cache.load_keyed(key, gif.clone());
        let keyed_still = cache.load_keyed_with_limits(key, gif.clone(), first_only);
        assert_ne!(keyed_anim.id(), keyed_still.id());
        assert_eq!(keyed_anim.wait(), Ok([16, 8]));
        assert!(keyed_anim.is_animated());
        assert_eq!(keyed_still.wait(), Ok([16, 8]));
        assert!(!keyed_still.is_animated());
        assert_eq!(keyed_still.decoded_bytes(), gif_initial);

        // Precedence over stream_animations_over on unscaled and scaled loads.
        let streamed_unscaled = cache.load_with_limits(gif.clone(), ImageLimits::new().with_stream_animations_over(0));
        let overridden_unscaled = cache.load_with_limits(gif.clone(), first_over_stream);
        assert_ne!(streamed_unscaled.id(), overridden_unscaled.id());
        assert_eq!(streamed_unscaled.wait(), Ok([16, 8]));
        assert!(streamed_unscaled.is_animated());
        assert_eq!(overridden_unscaled.wait(), Ok([16, 8]));
        assert!(!overridden_unscaled.is_animated());
        assert_eq!(overridden_unscaled.decoded_bytes(), gif_initial);

        let streamed_scaled = cache.load_scaled_with_limits(
            gif.clone(),
            8.0,
            1.0,
            ImageLimits::new().with_stream_animations_over(0),
        );
        let overridden_scaled = cache.load_scaled_with_limits(gif.clone(), 8.0, 1.0, first_over_stream);
        assert_ne!(streamed_scaled.id(), overridden_scaled.id());
        assert_eq!(streamed_scaled.wait(), Ok([8, 4]));
        assert!(streamed_scaled.is_animated());
        assert_eq!(overridden_scaled.wait(), Ok([8, 4]));
        assert!(!overridden_scaled.is_animated());

        // file_scaled_with_limits honors first_frame_only over stream_animations_over.
        let path = std::env::temp_dir().join(format!("rune-3609-first-frame-{}.gif", std::process::id()));
        std::fs::write(&path, &gif).unwrap();
        let file_still = cache.file_scaled_with_limits(&path, 8.0, 1.0, first_over_stream);
        assert_eq!(file_still.wait(), Ok([8, 4]));
        assert!(!file_still.is_animated());
        let _removed = std::fs::remove_file(&path);

        // Tighter dimension limits still reject oversized animated inputs.
        assert!(cache.load_with_limits(gif, first_only.with_max_side(8)).wait().is_err());

        // Animated WebP: sub-rect frame 0 composited on transparency (ignoring magenta ANIM bg).
        let webp = encode_subrect_animated_webp();
        let anim_webp = cache.load(webp.clone());
        let still_webp = cache.load_with_limits(webp, first_only);
        assert_eq!(anim_webp.wait(), Ok([4, 4]));
        assert!(anim_webp.is_animated());
        assert_eq!(still_webp.wait(), Ok([4, 4]));
        assert!(!still_webp.is_animated());
        let webp_mip_sum: usize = (0..still_webp.mip_count())
            .map(|l| still_webp.with_mip(l, |_, _, b| b.len()).unwrap())
            .sum();
        assert_eq!(still_webp.decoded_bytes(), webp_mip_sum);
        assert_eq!(still_webp.to_rgba(), anim_webp.to_rgba());
        let (_, _, w_rgba) = still_webp.to_rgba().unwrap();
        assert_eq!(&w_rgba[0..4], &[0, 0, 0, 0]);
        let at_2_2 = (2 * 4 + 2) * 4;
        assert_eq!(&w_rgba[at_2_2..at_2_2 + 4], &[0, 200, 0, 255]);

        // APNG with skipped IDAT fallback + sub-rect frame 0 + Display P3 cICP.
        let apng = encode_skipped_idat_subrect_apng(Some([12, 13, 0, 1]), false);
        let anim_apng = cache.load(apng.clone());
        let still_apng = cache.load_with_limits(apng, first_only);
        assert_eq!(anim_apng.wait(), Ok([8, 4]));
        assert!(anim_apng.is_animated());
        assert_eq!(still_apng.wait(), Ok([8, 4]));
        assert!(!still_apng.is_animated());
        assert_eq!(still_apng.gamut(), ColorGamut::DisplayP3);
        let apng_mip_sum: usize = (0..still_apng.mip_count())
            .map(|l| still_apng.with_mip(l, |_, _, b| b.len()).unwrap())
            .sum();
        assert_eq!(still_apng.decoded_bytes(), apng_mip_sum);
        assert_eq!(still_apng.to_rgba(), anim_apng.to_rgba());
        // Corner (0, 0) is transparent (not yellow IDAT fallback); (2, 1) is cyan animation frame 0.
        still_apng.with_mip(0, |w, h, bytes| {
            assert_eq!((w, h), (8, 4));
            assert_eq!(&bytes[0..4], &[0, 0, 0, 0]);
            let at_2_1 = (8 + 2) * 4;
            assert_eq!(&bytes[at_2_1..at_2_1 + 4], &[0, 200, 255, 255]);
        }).unwrap();

        // Corrupt frame 1 is never decoded when first_frame_only is enabled.
        let apng_bad_f1 = encode_skipped_idat_subrect_apng(None, true);
        let still_bad_f1 = cache.load_with_limits(apng_bad_f1, first_only);
        assert_eq!(still_bad_f1.wait(), Ok([8, 4]));
        assert!(!still_bad_f1.is_animated());

        // Still PNG continues to decode normally (unscaled and scaled) under first_frame_only.
        let still_png_bytes = encode_solid_png(16, 8, [10, 20, 30, 255]);
        let still_png = cache.load_with_limits(still_png_bytes.clone(), first_only);
        let scaled_still_png = cache.load_scaled_with_limits(still_png_bytes, 8.0, 1.0, first_only);
        assert_eq!(still_png.wait(), Ok([16, 8]));
        assert!(!still_png.is_animated());
        assert_eq!(scaled_still_png.wait(), Ok([8, 4]));
        assert!(!scaled_still_png.is_animated());
    }
}

#[test]
fn image_limits_max_encoded_bytes_default_clamp_and_hash_eq() {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    fn std_hash(limits: ImageLimits) -> u64 {
        let mut hasher = DefaultHasher::new();
        limits.hash(&mut hasher);
        hasher.finish()
    }

    fn key_hash(limits: ImageLimits) -> [u8; 32] {
        let mut hasher = rune_core::blake3::Hasher::new();
        crate::decode::hash_limits(&mut hasher, limits);
        *hasher.finalize().as_bytes()
    }

    let def = ImageLimits::default();
    assert_eq!(def.max_encoded_bytes(), MAX_ALLOC);
    assert!(def.is_default());

    let capped = ImageLimits::new().with_max_encoded_bytes(128);
    assert_eq!(capped.max_encoded_bytes(), 128);
    assert!(!capped.is_default());
    assert_eq!(capped.for_source_decode().max_encoded_bytes(), 128);
    assert_eq!(capped.for_probe().max_encoded_bytes(), 128);
    assert_eq!(capped.for_web_scaled_preflight().max_encoded_bytes(), 128);
    assert_ne!(capped, def);
    assert_ne!(key_hash(capped), key_hash(def));

    let same_capped = ImageLimits::new().with_max_encoded_bytes(128);
    assert_eq!(capped, same_capped);
    assert_eq!(std_hash(capped), std_hash(same_capped));
    assert_eq!(key_hash(capped), key_hash(same_capped));

    let zero = ImageLimits::new().with_max_encoded_bytes(0);
    assert_eq!(zero.max_encoded_bytes(), 0);
    assert!(!zero.is_default());
    assert_ne!(zero, capped);
    assert_ne!(key_hash(zero), key_hash(capped));

    // Values at or above MAX_ALLOC clamp to MAX_ALLOC and match default.
    let at_max = capped.with_max_encoded_bytes(MAX_ALLOC);
    let over_max = ImageLimits::new().with_max_encoded_bytes(MAX_ALLOC.saturating_add(1));
    let u64_max = ImageLimits::new().with_max_encoded_bytes(u64::MAX);
    assert_eq!(at_max, def);
    assert_eq!(over_max, def);
    assert_eq!(u64_max, def);
    assert!(at_max.is_default());
    assert!(over_max.is_default());
    assert!(u64_max.is_default());
    assert_eq!(std_hash(over_max), std_hash(def));
    assert_eq!(key_hash(over_max), key_hash(def));
}
