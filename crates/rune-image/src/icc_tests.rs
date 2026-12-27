use super::*;

use crate::icc::{MAX_PROFILE_BYTES, RgbColorAction, RgbTransform, RgbaColorAction, Transform, classify_rgb, classify_rgba};
use crate::readback::{decoded_to_rgba, with_decoded_copy_pixels};

fn display_p3_icc() -> Vec<u8> {
    crate::test_fixtures::icc_display_p3()
}

fn adobe_rgb_icc() -> Vec<u8> {
    crate::test_fixtures::icc_adobe_rgb()
}

fn dci_p3_icc() -> Vec<u8> {
    crate::test_fixtures::icc_dci_p3()
}

fn bt2020_icc() -> Vec<u8> {
    crate::test_fixtures::icc_bt2020()
}

fn rec709_icc() -> Vec<u8> {
    crate::test_fixtures::icc_rec709()
}

fn srgb_icc() -> Vec<u8> {
    crate::test_fixtures::icc_srgb()
}

fn encode_png_rgba(w: u32, h: u32, rgba: &[u8], icc: Option<Vec<u8>>) -> Vec<u8> {
    crate::test_fixtures::encode_png_rgba(w, h, rgba, icc.as_deref())
}

/// Inserts a PNG3 `cICP` chunk right after `IHDR` (before `IDAT`).
fn inject_png_cicp(png: &[u8], cicp: [u8; 4]) -> Vec<u8> {
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    let ihdr_len = u32::from_be_bytes(png[8..12].try_into().unwrap()) as usize;
    let split = 8 + 12 + ihdr_len;
    let mut out = Vec::with_capacity(png.len() + 16);
    out.extend_from_slice(&png[..split]);
    push_png_chunk(&mut out, b"cICP", &cicp);
    out.extend_from_slice(&png[split..]);
    out
}

/// Wraps `raw` in a valid RFC 1950 zlib stream using uncompressed stored deflate blocks.
fn zlib_stored(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + 32);
    out.extend_from_slice(&[0x78, 0x01]);
    let mut pos = 0;
    loop {
        let len = (raw.len() - pos).min(65_535);
        let is_final = pos + len == raw.len();
        out.push(u8::from(is_final));
        let len16 = len as u16;
        out.extend_from_slice(&len16.to_le_bytes());
        out.extend_from_slice(&(!len16).to_le_bytes());
        out.extend_from_slice(&raw[pos..pos + len]);
        pos += len;
        if is_final {
            break;
        }
    }
    let (mut s1, mut s2) = (1u32, 0u32);
    for &b in raw {
        s1 = (s1 + u32::from(b)) % 65_521;
        s2 = (s2 + s1) % 65_521;
    }
    out.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());
    out
}

fn push_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    let mut c = !0u32;
    for &b in kind.iter().chain(body.iter()) {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = (c >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(c & 1));
        }
    }
    out.extend_from_slice(&(!c).to_be_bytes());
}

/// Builds a valid 2-frame RGBA8 APNG (dispose=Background, blend=Source) with an optional `iCCP`
/// chunk and optional `cICP` chunk, working on every target without extra crate dependencies.
fn build_apng(w: u32, h: u32, frame0: &[u8], frame1: &[u8], icc: Option<&[u8]>) -> Vec<u8> {
    let scanlines = |rgba: &[u8]| {
        let row_bytes = w as usize * 4;
        let mut raw = Vec::with_capacity((row_bytes + 1) * h as usize);
        for row in rgba.chunks_exact(row_bytes) {
            raw.push(0); // filter: None
            raw.extend_from_slice(row);
        }
        zlib_stored(&raw)
    };
    let fctl = |seq: u32| {
        let mut d = Vec::with_capacity(26);
        d.extend_from_slice(&seq.to_be_bytes());
        d.extend_from_slice(&w.to_be_bytes());
        d.extend_from_slice(&h.to_be_bytes());
        d.extend_from_slice(&0u32.to_be_bytes()); // x_offset
        d.extend_from_slice(&0u32.to_be_bytes()); // y_offset
        d.extend_from_slice(&100u16.to_be_bytes()); // delay_num
        d.extend_from_slice(&1000u16.to_be_bytes()); // delay_den
        d.push(1); // dispose_op = Background
        d.push(0); // blend_op = Source
        d
    };

    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&w.to_be_bytes());
    ihdr[4..8].copy_from_slice(&h.to_be_bytes());
    ihdr[8] = 8; // 8-bit
    ihdr[9] = 6; // RGBA
    push_png_chunk(&mut png, b"IHDR", &ihdr);
    if let Some(profile) = icc {
        let mut iccp = b"ICC\0".to_vec();
        iccp.push(0); // deflate compression
        iccp.extend_from_slice(&zlib_stored(profile));
        push_png_chunk(&mut png, b"iCCP", &iccp);
    }
    let mut actl = Vec::with_capacity(8);
    actl.extend_from_slice(&2u32.to_be_bytes()); // num_frames
    actl.extend_from_slice(&0u32.to_be_bytes()); // num_plays (infinite)
    push_png_chunk(&mut png, b"acTL", &actl);
    push_png_chunk(&mut png, b"fcTL", &fctl(0));
    push_png_chunk(&mut png, b"IDAT", &scanlines(frame0));
    push_png_chunk(&mut png, b"fcTL", &fctl(1));
    let mut fdat = 2u32.to_be_bytes().to_vec();
    fdat.extend_from_slice(&scanlines(frame1));
    push_png_chunk(&mut png, b"fdAT", &fdat);
    push_png_chunk(&mut png, b"IEND", &[]);
    png
}

#[test]
fn display_p3_profile_classification_distinguishes_p3_from_other_gamuts() {
    // Display P3 (moxcms canonical + 1024-entry LUT TRC variant mimicking Apple Display P3.icc).
    assert!(matches!(classify_rgba(Some(&display_p3_icc()), None), RgbaColorAction::Keep(ColorGamut::DisplayP3)));
    assert!(matches!(classify_rgb(Some(&display_p3_icc()), None), RgbColorAction::Keep(ColorGamut::DisplayP3)));

    let lut_p3_bytes = crate::test_fixtures::icc_display_p3_lut1024();
    assert!(
        matches!(classify_rgba(Some(&lut_p3_bytes), None), RgbaColorAction::Keep(ColorGamut::DisplayP3)),
        "Apple-style Display P3 profile with 1024-entry curv LUT must classify as DisplayP3",
    );

    // sRGB and untagged keep Srgb without CPU conversion.
    assert!(matches!(classify_rgba(None, None), RgbaColorAction::Keep(ColorGamut::Srgb)));
    assert!(matches!(classify_rgba(Some(&srgb_icc()), None), RgbaColorAction::Keep(ColorGamut::Srgb)));
    assert!(matches!(classify_rgb(Some(&srgb_icc()), None), RgbColorAction::Keep(ColorGamut::Srgb)));

    // Adobe RGB, DCI-P3 (gamma 2.6), Rec.2020, and Rec.709 must NOT classify as Display P3.
    for (name, profile) in [
        ("AdobeRGB", adobe_rgb_icc()),
        ("DCI-P3", dci_p3_icc()),
        ("Rec.2020", bt2020_icc()),
        ("Rec.709", rec709_icc()),
    ] {
        assert!(
            matches!(classify_rgba(Some(&profile), None), RgbaColorAction::Convert(_)),
            "{name} must convert to sRGB, not be tagged DisplayP3",
        );
        assert!(
            matches!(classify_rgb(Some(&profile), None), RgbColorAction::Convert(_)),
            "{name} RGB must convert to sRGB, not be tagged DisplayP3",
        );
    }

    // PNG3 cICP overrides ICC per spec.
    assert!(matches!(classify_rgba(None, Some(ColorGamut::DisplayP3)), RgbaColorAction::Keep(ColorGamut::DisplayP3)));
    assert!(matches!(classify_rgba(Some(&display_p3_icc()), Some(ColorGamut::Srgb)), RgbaColorAction::Keep(ColorGamut::Srgb)));
}

#[test]
fn display_p3_png_preserves_gamut_and_converts_on_readback_while_adobe_rgb_converts_on_decode() {
    let p3_pixels: [[u8; 4]; 8] = [
        [255, 0, 0, 255],
        [200, 120, 60, 255],
        [0, 200, 0, 255],
        [30, 200, 220, 255],
        [200, 60, 120, 255],
        [60, 120, 200, 255],
        [128, 128, 128, 255],
        [250, 250, 250, 255],
    ];
    // Exact CSS Color 4 Display P3 -> clamped sRGB reference values (`[200, 120, 60]` -> 42.36 -> 42;
    // moxcms ICC D50 round-trip lands within ±1 at 43):
    let expected_p3_srgb: [[u8; 4]; 8] = [
        [255, 0, 0, 255],
        [213, 115, 42, 255],
        [0, 204, 0, 255],
        [0, 204, 223, 255],
        [217, 42, 121, 255],
        [30, 122, 206, 255],
        [128, 128, 128, 255],
        [250, 250, 250, 255],
    ];
    let p3_raw: Vec<u8> = p3_pixels.into_iter().flatten().collect();
    let expected_raw: Vec<u8> = expected_p3_srgb.into_iter().flatten().collect();

    let p3_png = encode_png_rgba(8, 1, &p3_raw, Some(display_p3_icc()));
    let decoded = decode(&p3_png).unwrap();
    assert_eq!(decoded.gamut, ColorGamut::DisplayP3, "Display P3 PNG must preserve ColorGamut::DisplayP3");
    assert_eq!(decoded.mips[0].pixels.as_ref(), p3_raw, "Display P3 opaque mip 0 must keep native P3 bytes unclipped");
    assert_eq!(decoded_to_rgba(&decoded), Some((8, 1, expected_raw.clone())), "to_rgba() must return clamped sRGB");
    with_decoded_copy_pixels(&decoded, |cp| match cp {
        CopyPixels::Straight { width, height, bytes } => {
            assert_eq!((width, height), (8, 1));
            assert_eq!(bytes.as_ref(), expected_raw.as_slice());
        }
        CopyPixels::PremulMip0 { .. } => panic!("Display P3 copy pixels must convert to straight sRGB"),
    })
    .unwrap();
    // sRGB-only helper png_rgba8() still converts Display P3 to sRGB via moxcms (within ±1 of CSS Color 4).
    let png_srgb = png_rgba8(&p3_png).unwrap().into_raw();
    assert!(
        png_srgb.iter().zip(&expected_raw).all(|(&a, &b)| a.abs_diff(b) <= 1),
        "png_rgba8() must convert Display P3 PNG to sRGB: {png_srgb:?} vs {expected_raw:?}",
    );

    // PNG3 cICP-only Display P3 PNG (no iCCP) also preserves DisplayP3 and converts on readback/png_rgba8.
    let untagged_png = encode_png_rgba(8, 1, &p3_raw, None);
    let cicp_p3_png = inject_png_cicp(&untagged_png, [12, 13, 0, 1]);
    let cicp_dec = decode(&cicp_p3_png).unwrap();
    assert_eq!(cicp_dec.gamut, ColorGamut::DisplayP3);
    assert_eq!(cicp_dec.mips[0].pixels.as_ref(), p3_raw);
    assert_eq!(decoded_to_rgba(&cicp_dec), Some((8, 1, expected_raw.clone())));
    assert_eq!(png_rgba8(&cicp_p3_png).unwrap().into_raw(), expected_raw);
    assert_eq!(
        png_rgba8_with_limits(&cicp_p3_png, ImageLimits::new().with_max_side(8)).unwrap().into_raw(),
        expected_raw
    );
    assert_eq!(
        png_rgba8_with_limits(&p3_png, ImageLimits::new().with_max_side(8)).unwrap().into_raw(),
        png_srgb
    );

    // ICNS wrapping a Display P3 PNG also preserves Display P3.
    let mut icns = b"icns".to_vec();
    icns.extend_from_slice(&((p3_png.len() + 16) as u32).to_be_bytes());
    icns.extend_from_slice(b"icp4");
    icns.extend_from_slice(&((p3_png.len() + 8) as u32).to_be_bytes());
    icns.extend_from_slice(&p3_png);
    let icns_dec = decode(&icns).unwrap();
    assert_eq!(icns_dec.gamut, ColorGamut::DisplayP3);
    assert_eq!(icns_dec.mips[0].pixels.as_ref(), p3_raw);
    assert_eq!(decoded_to_rgba(&icns_dec), Some((8, 1, expected_raw)));

    // Adobe RGB PNG still converts to sRGB on decode and reports ColorGamut::Srgb.
    let adobe_raw = vec![200, 120, 60, 255, 10, 10, 10, 255];
    let adobe_png = encode_png_rgba(2, 1, &adobe_raw, Some(adobe_rgb_icc()));
    let adobe_decoded = decode(&adobe_png).unwrap();
    assert_eq!(adobe_decoded.gamut, ColorGamut::Srgb);
    // Exact continuous Adobe RGB (gamma 563/256) -> sRGB for [10, 10, 10] is 2.66 -> 3.
    assert_eq!(adobe_decoded.mips[0].pixels.as_ref(), vec![224, 121, 53, 255, 3, 3, 3, 255]);
    assert_eq!(png_rgba8(&adobe_png).unwrap().into_raw(), vec![224, 121, 53, 255, 3, 3, 3, 255]);
    assert_eq!(
        png_rgba8_with_limits(&adobe_png, ImageLimits::new().with_max_side(2)).unwrap().into_raw(),
        vec![224, 121, 53, 255, 3, 3, 3, 255]
    );
}

#[test]
fn display_p3_preserves_alpha_through_premultiplication_scaling_and_readback() {
    let alphas = [0u8, 1, 64, 128, 200, 255];
    let mut src = Vec::with_capacity(alphas.len() * 4);
    for a in alphas {
        src.extend_from_slice(&[200, 120, 60, a]);
    }
    let p3_png = encode_png_rgba(alphas.len() as u32, 1, &src, Some(display_p3_icc()));

    // Straight-alpha output from png_rgba8() keeps exact alpha and converts RGB to sRGB.
    let straight = png_rgba8(&p3_png).unwrap().into_raw();
    let mut expected_straight = Vec::with_capacity(alphas.len() * 4);
    for a in alphas {
        expected_straight.extend_from_slice(&[213, 115, 42, a]);
    }
    assert_eq!(straight, expected_straight);

    // decode() keeps Display P3 in mip 0 premultiplied in linear Display P3 light.
    let decoded = decode(&p3_png).unwrap();
    assert_eq!(decoded.gamut, ColorGamut::DisplayP3);
    let expected_premul = mip_chain(alphas.len() as u32, 1, &src).unwrap();
    assert_eq!(decoded.mips[0].pixels, expected_premul.mips[0].pixels);

    // to_rgba() un-premultiplies in linear Display P3 and converts to sRGB (exact on opaque,
    // zeroed on transparent, close on mid-alpha).
    let (_, _, rb) = decoded_to_rgba(&decoded).unwrap();
    assert_eq!(&rb[0..4], &[0, 0, 0, 0]);
    assert_eq!(&rb[20..24], &[213, 115, 42, 255]);
    for (idx, a) in [(2, 64u8), (3, 128), (4, 200)] {
        let px = &rb[idx * 4..idx * 4 + 4];
        assert_eq!(px[3], a);
        assert!(px[0].abs_diff(213) <= 3 && px[1].abs_diff(115) <= 3 && px[2].abs_diff(42) <= 3, "a={a}: {px:?}");
    }

    // load_scaled() preserves Display P3 through row-streamed linear-light downsampling.
    let solid_8x8 = [200u8, 120, 60, 255].repeat(8 * 8);
    let big_p3_png = encode_png_rgba(8, 8, &solid_8x8, Some(display_p3_icc()));
    let scaled = decode_scaled(&big_p3_png, 2).unwrap();
    assert_eq!(scaled.gamut, ColorGamut::DisplayP3);
    assert_eq!((scaled.mips[0].width, scaled.mips[0].height), (2, 2));
    assert_eq!(scaled.mips[0].pixels.as_ref(), [200u8, 120, 60, 255].repeat(2 * 2));
    assert_eq!(decoded_to_rgba(&scaled).unwrap().2, [213u8, 115, 42, 255].repeat(2 * 2));

    // Scaled Adobe RGB PNG still converts to sRGB before linear-light downsampling.
    let big_adobe_png = encode_png_rgba(8, 8, &solid_8x8, Some(adobe_rgb_icc()));
    let scaled_adobe = decode_scaled(&big_adobe_png, 2).unwrap();
    assert_eq!(scaled_adobe.gamut, ColorGamut::Srgb);
    assert_eq!(scaled_adobe.mips[0].pixels.as_ref(), [224u8, 121, 53, 255].repeat(2 * 2));
}

#[test]
fn srgb_tagged_and_untagged_images_stay_byte_identical_via_identity_probe() {
    assert!(Transform::to_srgb(&srgb_icc()).is_none(), "sRGB profile must be skipped by the 125-colour probe");
    assert!(Transform::to_srgb(&display_p3_icc()).is_some(), "Display P3 must build a transform for sRGB-only callers");

    let mut pixels = Vec::with_capacity(16 * 16 * 4);
    for i in 0u32..256 {
        pixels.extend_from_slice(&[(i as u8), ((i * 3) as u8), ((255 - i) as u8), if i % 5 == 0 { 128 } else { 255 }]);
    }
    let untagged = encode_png_rgba(16, 16, &pixels, None);
    let tagged = encode_png_rgba(16, 16, &pixels, Some(srgb_icc()));
    let dec_tagged = decode(&tagged).unwrap();
    let dec_untagged = decode(&untagged).unwrap();
    assert_eq!(dec_tagged.gamut, ColorGamut::Srgb);
    assert_eq!(dec_tagged.mips[0].pixels, dec_untagged.mips[0].pixels);
    assert_eq!(png_rgba8(&tagged).unwrap().into_raw(), png_rgba8(&untagged).unwrap().into_raw());
}

#[test]
fn non_rgb_oversized_empty_and_corrupt_profiles_fall_back_safely() {
    assert!(Transform::to_srgb(&[]).is_none());
    let oversized = vec![0u8; MAX_PROFILE_BYTES + 1];
    assert!(Transform::to_srgb(&oversized).is_none());

    // Non-sRGB Grayscale ICC profile (gamma 1.8) converts luminance to sRGB while preserving alpha.
    let gray_icc = crate::test_fixtures::icc_gray_gamma(1.8);
    assert!(Transform::to_srgb(&gray_icc).is_some());
    let src = vec![128, 128, 128, 255, 80, 80, 80, 255];
    let gray_png = encode_png_rgba(2, 1, &src, Some(gray_icc));
    let dec_gray = decode(&gray_png).unwrap();
    assert_eq!(dec_gray.gamut, ColorGamut::Srgb);
    assert!(dec_gray.mips[0].pixels[0].abs_diff(146) <= 1 && dec_gray.mips[0].pixels[3] == 255);

    // CMYK colour space header ('CMYK' at offset 16..20) -> safe no-op.
    let mut cmyk_icc = display_p3_icc();
    cmyk_icc[16..20].copy_from_slice(b"CMYK");
    assert!(Transform::to_srgb(&cmyk_icc).is_none());
    assert!(matches!(classify_rgba(Some(&cmyk_icc), None), RgbaColorAction::Keep(ColorGamut::Srgb)));

    // Corrupt, truncated, and fuzzed profiles never panic and never fail image decode.
    let base = display_p3_icc();
    let mut seed = 0x1234_5678_9abc_def0u64;
    let mut next_u64 = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for len in [1, 4, 32, 127, 128, 132, base.len() / 2, base.len() - 1] {
        let _ = Transform::to_srgb(&base[..len]);
        let _ = classify_rgba(Some(&base[..len]), None);
    }
    for _ in 0..300 {
        let mut mutated = base.clone();
        let flips = (next_u64() % 16) + 1;
        for _ in 0..flips {
            let idx = (next_u64() as usize) % mutated.len();
            mutated[idx] = next_u64() as u8;
        }
        let _ = Transform::to_srgb(&mutated);
        let _ = classify_rgba(Some(&mutated), None);
    }
    let broken_png = encode_png_rgba(2, 1, &src, Some(b"not a valid icc profile at all".to_vec()));
    let dec_broken = decode(&broken_png).unwrap();
    assert_eq!(dec_broken.gamut, ColorGamut::Srgb);
    assert_eq!(dec_broken.mips[0].pixels.as_ref(), src);

    // Empty and short slices passed directly to apply_rgba do not panic.
    let transform = Transform::to_srgb(&base).unwrap();
    let mut empty = Vec::new();
    transform.apply_rgba(&mut empty);
    let mut tail = vec![10, 20, 30];
    transform.apply_rgba(&mut tail);
    assert_eq!(tail, vec![10, 20, 30]);
}

#[test]
fn apng_preserves_display_p3_and_converts_adobe_rgb_across_frames() {
    let frame0: Vec<u8> = [[200, 120, 60, 255], [0, 200, 0, 128], [128, 128, 128, 255]]
        .into_iter()
        .flatten()
        .collect();
    let frame1: Vec<u8> = [[30, 200, 220, 255], [200, 60, 120, 255], [60, 120, 200, 255]]
        .into_iter()
        .flatten()
        .collect();

    let untagged = build_apng(3, 1, &frame0, &frame1, None);
    let raw_dec = decode(&untagged).unwrap();
    assert_eq!(raw_dec.gamut, ColorGamut::Srgb);
    assert_eq!(&raw_dec.mips[0].pixels[0..4], &[200, 120, 60, 255]);
    assert_eq!(&raw_dec.motion.as_ref().unwrap().eager_frames().unwrap()[0][0].pixels[0..4], &[30, 200, 220, 255]);

    // Display P3 APNG preserves ColorGamut::DisplayP3 and native P3 bytes across every frame.
    let p3_apng = build_apng(3, 1, &frame0, &frame1, Some(&display_p3_icc()));
    let dec = decode(&p3_apng).unwrap();
    assert_eq!(dec.gamut, ColorGamut::DisplayP3);
    let expected_f0 = mip_chain(3, 1, &frame0).unwrap();
    let expected_f1 = mip_chain(3, 1, &frame1).unwrap();
    assert_eq!(dec.mips[0].pixels, expected_f0.mips[0].pixels, "APNG frame 0 preserves Display P3");
    let motion = dec.motion.as_ref().expect("APNG decoded as animation");
    let frames = motion.eager_frames().expect("eager APNG motion");
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0][0].pixels, expected_f1.mips[0].pixels, "APNG frame 1 preserves Display P3");
    // Readback still returns clamped sRGB for frame 0.
    let (_, _, rb) = decoded_to_rgba(&dec).unwrap();
    assert_eq!(&rb[0..4], &[213, 115, 42, 255]);

    // Streamed Display P3 APNG also preserves ColorGamut::DisplayP3.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        let limits = ImageLimits::new().with_stream_animations_over(1);
        let streamed = crate::decode::decode_with_limits_alive(Arc::from(p3_apng), limits, &|| true)
            .unwrap()
            .unwrap();
        assert_eq!(streamed.gamut, ColorGamut::DisplayP3);
        assert!(streamed.motion.as_ref().unwrap().is_stream());
        assert_eq!(streamed.mips[0].pixels, expected_f0.mips[0].pixels);
    }

    // Adobe RGB APNG still converts every frame to sRGB on decode.
    let adobe_apng = build_apng(3, 1, &frame0, &frame1, Some(&adobe_rgb_icc()));
    let adobe_dec = decode(&adobe_apng).unwrap();
    assert_eq!(adobe_dec.gamut, ColorGamut::Srgb);
    assert_eq!(&adobe_dec.mips[0].pixels[0..4], &[224, 121, 53, 255]);
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "jpeg"))]
#[test]
fn jpeg_preserves_display_p3_with_exif_orientation() {
    let rgb = [0u8, 200, 0].repeat(16 * 8);
    let encoded = crate::test_fixtures::encode_jpeg_rgb(16, 8, &rgb, 100, Some(&display_p3_icc()));

    // Splice an APP1 EXIF Orientation = 6 (90° CW) segment right after SOI to verify both EXIF
    // orientation and Display P3 gamut preservation apply together.
    let mut tiff = b"II*\0".to_vec();
    tiff.extend_from_slice(&8u32.to_le_bytes());
    tiff.extend_from_slice(&1u16.to_le_bytes());
    tiff.extend_from_slice(&[0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0]);
    tiff.extend_from_slice(&0u32.to_le_bytes());
    let mut app1 = b"Exif\0\0".to_vec();
    app1.extend_from_slice(&tiff);
    let mut jpeg = encoded[..2].to_vec();
    jpeg.extend_from_slice(&[0xff, 0xe1]);
    jpeg.extend_from_slice(&(app1.len() as u16 + 2).to_be_bytes());
    jpeg.extend_from_slice(&app1);
    jpeg.extend_from_slice(&encoded[2..]);

    let dec = decode(&jpeg).unwrap();
    assert_eq!(dec.gamut, ColorGamut::DisplayP3);
    assert_eq!((dec.mips[0].width, dec.mips[0].height), (8, 16));
    let px = &dec.mips[0].pixels[0..4];
    assert!(px[0] <= 2 && px[1].abs_diff(200) <= 2 && px[2] <= 2 && px[3] == 255, "unexpected Display P3 JPEG pixel: {px:?}");
    let (_, _, rb) = decoded_to_rgba(&dec).unwrap();
    assert!(rb[0] <= 2 && rb[1].abs_diff(204) <= 2 && rb[2] <= 2 && rb[3] == 255, "readback must convert to sRGB: {:?}", &rb[0..4]);
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "gif"))]
fn build_lossless_gif(palette: &[[u8; 3]; 8], frames: &[&[u8]], icc: Option<&[u8]>) -> Vec<u8> {
    let w = frames[0].len() as u16;
    let h = 1u16;
    let mut out = b"GIF89a".to_vec();
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&h.to_le_bytes());
    out.push(0x82); // GCT present, 8 entries (2^(2+1))
    out.push(0);
    out.push(0);
    for rgb in palette {
        out.extend_from_slice(rgb);
    }
    if frames.len() > 1 {
        out.extend_from_slice(&[0x21, 0xff, 0x0b]);
        out.extend_from_slice(b"NETSCAPE2.0");
        out.extend_from_slice(&[0x03, 0x01, 0x00, 0x00, 0x00]);
    }
    if let Some(profile) = icc {
        out.extend_from_slice(&[0x21, 0xff, 0x0b]);
        out.extend_from_slice(b"ICCRGBG1012");
        for chunk in profile.chunks(255) {
            out.push(chunk.len() as u8);
            out.extend_from_slice(chunk);
        }
        out.push(0);
    }
    for indices in frames {
        assert!(indices.len() <= 4, "4-bit LZW helper supports up to 4 pixels per frame");
        out.extend_from_slice(&[0x21, 0xf9, 0x04, 0x04, 10, 0, 0, 0]);
        out.push(0x2c);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&h.to_le_bytes());
        out.push(0);
        out.push(3); // LZW minimum code size = 3 -> 4-bit codes, clear=8, EOI=9
        let mut codes = Vec::with_capacity(indices.len() + 2);
        codes.push(8u8);
        codes.extend_from_slice(indices);
        codes.push(9u8);
        let mut packed = Vec::new();
        for pair in codes.chunks(2) {
            let lo = pair[0] & 0x0f;
            let hi = pair.get(1).copied().unwrap_or(0) & 0x0f;
            packed.push(lo | (hi << 4));
        }
        out.push(packed.len() as u8);
        out.extend_from_slice(&packed);
        out.push(0);
    }
    out.push(0x3b);
    out
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "gif"))]
#[test]
fn gif_still_and_animated_preserve_display_p3_and_convert_adobe_rgb() {
    let palette: [[u8; 3]; 8] = [
        [200, 120, 60],
        [0, 200, 0],
        [30, 200, 220],
        [200, 60, 120],
        [60, 120, 200],
        [128, 128, 128],
        [250, 250, 250],
        [0, 0, 0],
    ];
    let f0: &[u8] = &[0, 1, 5, 6];
    let f1: &[u8] = &[2, 3, 4, 5];

    // Untagged sanity check: raw values come through unchanged as Srgb.
    let untagged = build_lossless_gif(&palette, &[f0, f1], None);
    let raw_dec = decode(&untagged).unwrap();
    assert_eq!(raw_dec.gamut, ColorGamut::Srgb);
    assert_eq!(&raw_dec.mips[0].pixels[0..8], &[200, 120, 60, 255, 0, 200, 0, 255]);

    // Display P3 animated GIF: both frames keep native Display P3 pixels and tag ColorGamut::DisplayP3.
    let p3_gif = build_lossless_gif(&palette, &[f0, f1], Some(&display_p3_icc()));
    let dec = decode(&p3_gif).unwrap();
    assert_eq!(dec.gamut, ColorGamut::DisplayP3);
    assert_eq!(
        dec.mips[0].pixels.as_ref(),
        vec![200, 120, 60, 255, 0, 200, 0, 255, 128, 128, 128, 255, 250, 250, 250, 255],
    );
    let motion = dec.motion.as_ref().expect("2-frame GIF decoded as animation");
    let frames = motion.eager_frames().expect("eager GIF motion");
    assert_eq!(frames.len(), 1);
    assert_eq!(
        frames[0][0].pixels.as_ref(),
        vec![30, 200, 220, 255, 200, 60, 120, 255, 60, 120, 200, 255, 128, 128, 128, 255],
    );
    assert_eq!(
        decoded_to_rgba(&dec).unwrap().2,
        vec![213, 115, 42, 255, 0, 204, 0, 255, 128, 128, 128, 255, 250, 250, 250, 255],
    );

    // 1-frame Display P3 GIF (still) also preserves Display P3.
    let p3_still_gif = build_lossless_gif(&palette, &[f0], Some(&display_p3_icc()));
    let still_dec = decode(&p3_still_gif).unwrap();
    assert!(still_dec.motion.is_none());
    assert_eq!(still_dec.gamut, ColorGamut::DisplayP3);
    assert_eq!(
        still_dec.mips[0].pixels.as_ref(),
        vec![200, 120, 60, 255, 0, 200, 0, 255, 128, 128, 128, 255, 250, 250, 250, 255],
    );

    // Adobe RGB animated GIF converts to sRGB.
    let adobe_gif = build_lossless_gif(&palette, &[f0, f1], Some(&adobe_rgb_icc()));
    let adobe_dec = decode(&adobe_gif).unwrap();
    assert_eq!(adobe_dec.gamut, ColorGamut::Srgb);
    assert_eq!(&adobe_dec.mips[0].pixels[0..4], &[224, 121, 53, 255]);
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
fn push_riff_chunk(out: &mut Vec<u8>, fourcc: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(fourcc);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    if payload.len() % 2 == 1 {
        out.push(0);
    }
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
fn encode_webp_vp8l_chunk(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let still = crate::test_fixtures::encode_webp_rgba(w, h, rgba, None);
    // Skip 12-byte RIFF....WEBP header and return the VP8L chunk (header + payload + optional pad).
    assert_eq!(&still[12..16], b"VP8L");
    still[12..].to_vec()
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
fn build_animated_webp(w: u32, h: u32, frame0: &[u8], frame1: &[u8], icc: Option<&[u8]>) -> Vec<u8> {
    let mut body = b"WEBP".to_vec();
    let mut vp8x = [0u8; 10];
    vp8x[0] = (1 << 4) | (1 << 1) | if icc.is_some() { 1 << 5 } else { 0 }; // alpha + anim (+ icc)
    let wm1 = (w - 1).to_le_bytes();
    let hm1 = (h - 1).to_le_bytes();
    vp8x[4..7].copy_from_slice(&wm1[..3]);
    vp8x[7..10].copy_from_slice(&hm1[..3]);
    push_riff_chunk(&mut body, b"VP8X", &vp8x);
    if let Some(profile) = icc {
        push_riff_chunk(&mut body, b"ICCP", profile);
    }
    push_riff_chunk(&mut body, b"ANIM", &[0, 0, 0, 0, 0, 0]);
    for frame in [frame0, frame1] {
        let mut anmf = Vec::new();
        anmf.extend_from_slice(&[0, 0, 0, 0, 0, 0]); // x = 0, y = 0
        anmf.extend_from_slice(&wm1[..3]);
        anmf.extend_from_slice(&hm1[..3]);
        anmf.extend_from_slice(&100u32.to_le_bytes()[..3]); // 100 ms duration
        anmf.push(0x02); // do not alpha-blend over canvas
        anmf.extend_from_slice(&encode_webp_vp8l_chunk(w, h, frame));
        push_riff_chunk(&mut body, b"ANMF", &anmf);
    }
    let mut riff = b"RIFF".to_vec();
    riff.extend_from_slice(&(body.len() as u32).to_le_bytes());
    riff.extend_from_slice(&body);
    riff
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
#[test]
fn webp_still_and_animated_preserve_display_p3_and_convert_adobe_rgb() {
    let f0: Vec<u8> = [[200, 120, 60, 255], [0, 200, 0, 255], [128, 128, 128, 255], [250, 250, 250, 255]]
        .into_iter()
        .flatten()
        .collect();
    let f1: Vec<u8> = [[30, 200, 220, 255], [200, 60, 120, 255], [60, 120, 200, 255], [128, 128, 128, 255]]
        .into_iter()
        .flatten()
        .collect();

    // Still Display P3 WebP.
    let still = crate::test_fixtures::encode_webp_rgba(4, 1, &f0, Some(&display_p3_icc()));
    let still_dec = decode(&still).unwrap();
    assert!(still_dec.motion.is_none());
    assert_eq!(still_dec.gamut, ColorGamut::DisplayP3);
    assert_eq!(still_dec.mips[0].pixels.as_ref(), f0);
    assert_eq!(
        decoded_to_rgba(&still_dec).unwrap().2,
        vec![213, 115, 42, 255, 0, 204, 0, 255, 128, 128, 128, 255, 250, 250, 250, 255],
    );

    // Animated Display P3 WebP: both frames preserve Display P3.
    let untagged = build_animated_webp(4, 1, &f0, &f1, None);
    assert_eq!(decode(&untagged).unwrap().gamut, ColorGamut::Srgb);

    let p3_anim = build_animated_webp(4, 1, &f0, &f1, Some(&display_p3_icc()));
    let dec = decode(&p3_anim).unwrap();
    assert_eq!(dec.gamut, ColorGamut::DisplayP3);
    assert_eq!(dec.mips[0].pixels.as_ref(), f0);
    let motion = dec.motion.as_ref().expect("2-frame WebP decoded as animation");
    let frames = motion.eager_frames().expect("eager WebP motion");
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0][0].pixels.as_ref(), f1);

    // Animated Adobe RGB WebP converts to sRGB.
    let adobe_anim = build_animated_webp(4, 1, &f0, &f1, Some(&adobe_rgb_icc()));
    let adobe_dec = decode(&adobe_anim).unwrap();
    assert_eq!(adobe_dec.gamut, ColorGamut::Srgb);
    assert_eq!(&adobe_dec.mips[0].pixels[0..4], &[224, 121, 53, 255]);
}

#[test]
fn rgb_icc_conversion_matches_rgba_byte_for_byte_and_handles_edge_cases() {
    assert!(RgbTransform::to_srgb(&[]).is_none());
    assert!(RgbTransform::to_srgb(&vec![0u8; MAX_PROFILE_BYTES + 1]).is_none());
    assert!(RgbTransform::to_srgb(&srgb_icc()).is_none(), "sRGB profile must be skipped by RGB probe");
    let gray_icc = crate::test_fixtures::icc_gray_gamma(1.8);
    assert!(RgbTransform::to_srgb(&gray_icc).is_some());
    let mut cmyk_icc = display_p3_icc();
    cmyk_icc[16..20].copy_from_slice(b"CMYK");
    assert!(RgbTransform::to_srgb(&cmyk_icc).is_none());
    assert!(RgbTransform::to_srgb(b"not a valid icc profile").is_none());

    // Span multiple 1024-pixel (3 KiB) stack chunks plus a partial tail chunk.
    let pixel_count = 2_500usize;
    let mut rgb_src = Vec::with_capacity(pixel_count * 3);
    let mut rgba_src = Vec::with_capacity(pixel_count * 4);
    for i in 0..pixel_count {
        let r = ((i * 37) % 256) as u8;
        let g = ((i * 73 + 19) % 256) as u8;
        let b = ((i * 131 + 5) % 256) as u8;
        rgb_src.extend_from_slice(&[r, g, b]);
        rgba_src.extend_from_slice(&[r, g, b, 255]);
    }

    for profile in [display_p3_icc(), adobe_rgb_icc()] {
        let mut rgb = rgb_src.clone();
        let mut rgba = rgba_src.clone();
        crate::icc::convert_rgb_to_srgb(Some(&profile), &mut rgb);
        crate::icc::convert_rgba_to_srgb(Some(&profile), &mut rgba);
        let expected_rgb: Vec<u8> = rgba.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
        assert_eq!(rgb, expected_rgb, "RGB ICC conversion must match RGBA conversion byte-for-byte");
    }

    // Empty and short slices passed directly to apply_rgb do not panic.
    let transform = RgbTransform::to_srgb(&display_p3_icc()).unwrap();
    let mut empty = Vec::new();
    transform.apply_rgb(&mut empty);
    let mut tail = vec![10, 20];
    transform.apply_rgb(&mut tail);
    assert_eq!(tail, vec![10, 20]);
}

#[test]
fn load_scaled_preserves_display_p3_rgb_png_and_exif_jpeg() {
    let (w, h) = (32u32, 16u32);
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            rgb.extend_from_slice(&[
                if (x + y) % 2 == 0 { 200 } else { 30 },
                if y < h / 2 { 120 } else { 200 },
                if x < w / 2 { 60 } else { 220 },
            ]);
        }
    }
    let rgb_png = crate::test_fixtures::encode_png_rgb(w, h, &rgb, Some(&display_p3_icc()));

    let rgba: Vec<u8> = rgb.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect();
    let rgba_png = encode_png_rgba(w, h, &rgba, Some(display_p3_icc()));

    let scaled_rgb = decode_scaled(&rgb_png, 8).unwrap();
    let scaled_rgba = decode_scaled(&rgba_png, 8).unwrap();
    assert_eq!(scaled_rgb.gamut, ColorGamut::DisplayP3);
    assert_eq!(scaled_rgba.gamut, ColorGamut::DisplayP3);
    assert_eq!((scaled_rgb.mips[0].width, scaled_rgb.mips[0].height), (8, 4));
    assert_eq!(
        scaled_rgb.mips[0].pixels, scaled_rgba.mips[0].pixels,
        "load_scaled on Display P3 RGB8 PNG must match Display P3 RGBA8 PNG byte-for-byte",
    );
    assert!(scaled_rgb.mips[0].pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 255));

    // Scaled PNG3 cICP-only Display P3 PNG also preserves DisplayP3.
    let plain_rgb_png = crate::test_fixtures::encode_png_rgb(w, h, &rgb, None);
    let cicp_scaled = decode_scaled(&inject_png_cicp(&plain_rgb_png, [12, 13, 0, 1]), 8).unwrap();
    assert_eq!(cicp_scaled.gamut, ColorGamut::DisplayP3);
    assert_eq!(cicp_scaled.mips[0].pixels, scaled_rgb.mips[0].pixels);

    #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "jpeg"))]
    {
        let solid_rgb = [0u8, 200, 0].repeat(64 * 32);
        let encoded = crate::test_fixtures::encode_jpeg_rgb(64, 32, &solid_rgb, 100, Some(&display_p3_icc()));

        let mut tiff = b"II*\0".to_vec();
        tiff.extend_from_slice(&8u32.to_le_bytes());
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&[0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0]);
        tiff.extend_from_slice(&0u32.to_le_bytes());
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend_from_slice(&tiff);
        let mut jpeg = encoded[..2].to_vec();
        jpeg.extend_from_slice(&[0xff, 0xe1]);
        jpeg.extend_from_slice(&(app1.len() as u16 + 2).to_be_bytes());
        jpeg.extend_from_slice(&app1);
        jpeg.extend_from_slice(&encoded[2..]);

        let dec = decode_scaled(&jpeg, 16).unwrap();
        assert_eq!(dec.gamut, ColorGamut::DisplayP3);
        assert_eq!((dec.mips[0].width, dec.mips[0].height), (8, 16));
        for px in dec.mips[0].pixels.as_chunks::<4>().0 {
            assert!(
                px[0] <= 2 && px[1].abs_diff(200) <= 2 && px[2] <= 2 && px[3] == 255,
                "unexpected Display P3 scaled JPEG pixel: {px:?}",
            );
        }
        let (_, _, rb) = decoded_to_rgba(&dec).unwrap();
        assert!(rb[0] <= 2 && rb[1].abs_diff(204) <= 2 && rb[2] <= 2 && rb[3] == 255);
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn image_pixels_and_atlas_placed_propagate_color_gamut() {
    let cache = ImageCache::new(Arc::new(|| {}));
    let p3_png = encode_png_rgba(2, 1, &[255, 0, 0, 255, 200, 120, 60, 255], Some(display_p3_icc()));
    let srgb_png = encode_png_rgba(2, 1, &[255, 0, 0, 255, 200, 120, 60, 255], Some(srgb_icc()));

    let p3_img = cache.load(p3_png);
    let srgb_img = cache.load(srgb_png);
    assert_eq!(p3_img.wait(), Ok([2, 1]));
    assert_eq!(srgb_img.wait(), Ok([2, 1]));

    assert_eq!(p3_img.gamut(), ColorGamut::DisplayP3);
    assert_eq!(p3_img.pixels().gamut(), ColorGamut::DisplayP3);
    assert_eq!(srgb_img.gamut(), ColorGamut::Srgb);
    assert_eq!(srgb_img.pixels().gamut(), ColorGamut::Srgb);

    // Caller-supplied raw RGBA Pixels default to Srgb.
    let raw_px = Pixels::from_rgba(1, 1, vec![255, 0, 0, 255]);
    assert_eq!(raw_px.gamut(), ColorGamut::Srgb);

    let mut atlas = crate::pixels::ImageAtlas::default();
    let placed_p3 = atlas.place(p3_img.pixels(), [2.0, 1.0]).unwrap();
    let placed_srgb = atlas.place(srgb_img.pixels(), [2.0, 1.0]).unwrap();
    let placed_raw = atlas.place(&raw_px, [1.0, 1.0]).unwrap();
    assert_eq!(placed_p3.gamut, ColorGamut::DisplayP3);
    assert_eq!(placed_srgb.gamut, ColorGamut::Srgb);
    assert_eq!(placed_raw.gamut, ColorGamut::Srgb);

    // Readback through both Image and Pixels yields clamped sRGB.
    let expected = Some((2, 1, vec![255, 0, 0, 255, 213, 115, 42, 255]));
    assert_eq!(p3_img.to_rgba(), expected);
    assert_eq!(p3_img.pixels().to_rgba(), expected);
}

#[test]
fn png_rgba_bytes_srgb_skips_moxcms_preserves_cicp_and_png_rgba_keeps_full_icc() {
    let adobe_raw = vec![200, 120, 60, 255, 10, 10, 10, 255];
    let adobe_png = encode_png_rgba(2, 1, &adobe_raw, Some(adobe_rgb_icc()));
    let expected_srgb = vec![224, 121, 53, 255, 3, 3, 3, 255];

    // Text bitmap strike helper skips moxcms ICC conversion so text-only apps never root moxcms.
    assert_eq!(
        png_rgba_bytes_srgb(&adobe_png),
        Some((2, 1, adobe_raw)),
        "png_rgba_bytes_srgb must leave non-cICP ICC pixels unconverted"
    );

    // Pure-Rust PNG3 cICP Display P3 -> sRGB conversion stays active without moxcms (`[200, 120, 60]` -> 42.36 -> 42).
    let p3_pixel = vec![200, 120, 60, 255];
    let untagged_png = encode_png_rgba(1, 1, &p3_pixel, None);
    let cicp_p3_png = inject_png_cicp(&untagged_png, [12, 13, 0, 1]);
    assert_eq!(
        png_rgba_bytes_srgb(&cicp_p3_png),
        Some((1, 1, vec![213, 115, 42, 255])),
    );

    // Public png_rgba_bytes and png_rgba8 keep unconditional full moxcms ICC conversion.
    assert_eq!(png_rgba_bytes(&adobe_png), Some((2, 1, expected_srgb.clone())));
    assert_eq!(png_rgba8(&adobe_png).unwrap().into_raw(), expected_srgb);
}

#[test]
fn png_rgba8_with_options_preserves_encoded_channels_and_keeps_default_conversion() {
    let sample_rgba: Vec<u8> = [
        [200u8, 120, 60, 255],
        [200, 120, 60, 128],
        [200, 120, 60, 64],
        [200, 120, 60, 0],
        [30, 200, 220, 200],
    ]
    .into_iter()
    .flatten()
    .collect();

    let untagged_png = encode_png_rgba(5, 1, &sample_rgba, None);
    let cicp_p3_png = inject_png_cicp(&untagged_png, [12, 13, 0, 1]);
    let cicp_bt2020_png = inject_png_cicp(&untagged_png, [9, 13, 0, 1]);
    let icc_p3_png = encode_png_rgba(5, 1, &sample_rgba, Some(display_p3_icc()));
    let icc_adobe_png = encode_png_rgba(5, 1, &sample_rgba, Some(adobe_rgb_icc()));
    let both_cicp_and_icc_png = inject_png_cicp(&icc_adobe_png, [12, 13, 0, 1]);

    // Also cover non-RGBA PNG expansion (RGB8 -> straight RGBA8 with A = 255).
    let sample_rgb = [200u8, 120, 60, 30, 200, 220];
    let rgb_opts = rune_codecs::png::EncodeOptions {
        iccp: Some(("AdobeRGB", &adobe_rgb_icc())),
        ..rune_codecs::png::EncodeOptions::default()
    };
    let icc_adobe_rgb_png =
        rune_codecs::png::encode_rgb8_with_options(2, 1, &sample_rgb, &rgb_opts)
            .expect("encode RGB8 PNG with Adobe RGB ICC");
    let cicp_p3_rgb_png = inject_png_cicp(
        &rune_codecs::png::encode_rgb8(2, 1, &sample_rgb).expect("encode untagged RGB8 PNG"),
        [12, 13, 0, 1],
    );
    let expected_rgb_expanded = vec![200, 120, 60, 255, 30, 200, 220, 255];

    let default_opts = PngDecodeOptions::new();
    assert_eq!(default_opts, PngDecodeOptions::default());
    assert_eq!(default_opts.color_space_conversion(), ColorSpaceConversion::Default);

    let preserve_opts =
        PngDecodeOptions::new().with_color_space_conversion(ColorSpaceConversion::None);
    assert_eq!(preserve_opts.color_space_conversion(), ColorSpaceConversion::None);

    let untagged_decoded = png_rgba8(&untagged_png).expect("decode untagged PNG");
    assert_eq!(untagged_decoded.as_raw(), sample_rgba.as_slice());

    for (label, png) in [
        ("untagged", untagged_png.as_slice()),
        ("cICP Display P3", cicp_p3_png.as_slice()),
        ("cICP BT.2020", cicp_bt2020_png.as_slice()),
        ("iCCP Display P3", icc_p3_png.as_slice()),
        ("iCCP Adobe RGB", icc_adobe_png.as_slice()),
        ("cICP + iCCP", both_cicp_and_icc_png.as_slice()),
    ] {
        let converted =
            png_rgba8_with_options(png, default_opts).expect("default options decode must succeed");
        assert_eq!(
            converted,
            png_rgba8(png).expect("png_rgba8 decode must succeed"),
            "{label}: Default options must match png_rgba8()"
        );
        if label != "untagged" {
            assert_ne!(
                converted.as_raw(),
                untagged_decoded.as_raw(),
                "{label}: default conversion must actually transform non-sRGB samples"
            );
        }

        let preserved =
            png_rgba8_with_options(png, preserve_opts).expect("preserve decode must succeed");
        assert_eq!(
            preserved, untagged_decoded,
            "{label}: ColorSpaceConversion::None must match untagged straight RGBA8 bit-for-bit"
        );
    }

    // Non-RGBA RGB8 expansion preserves encoded channels with straight opaque alpha.
    for (label, png) in [
        ("RGB8 iCCP Adobe RGB", icc_adobe_rgb_png.as_slice()),
        ("RGB8 cICP Display P3", cicp_p3_rgb_png.as_slice()),
    ] {
        let converted = png_rgba8_with_options(png, default_opts).expect("default RGB8 decode");
        assert_eq!(converted, png_rgba8(png).expect("png_rgba8 RGB8 decode"));
        assert_ne!(converted.as_raw(), expected_rgb_expanded.as_slice(), "{label} converts by default");

        let preserved = png_rgba8_with_options(png, preserve_opts).expect("preserve RGB8 decode");
        assert_eq!(preserved.dimensions(), (2, 1));
        assert_eq!(
            preserved.as_raw(),
            expected_rgb_expanded.as_slice(),
            "{label}: RGB8 expansion in preserve mode must keep encoded channels and A = 255"
        );
    }

    // Input validation, CRC integrity checks, and decode budgets remain enforced in preserve mode.
    assert!(png_rgba8_with_options(b"", preserve_opts).is_err());
    assert!(png_rgba8_with_options(&icc_adobe_png[..icc_adobe_png.len() - 8], preserve_opts).is_err());

    let mut bad_crc = icc_adobe_png.clone();
    let last_byte = bad_crc.len() - 1;
    bad_crc[last_byte] ^= 0xff;
    assert!(
        png_rgba8_with_options(&bad_crc, preserve_opts).is_err(),
        "corrupted PNG chunk CRC must fail in preserve mode"
    );

    let mut over_budget_png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&8193u32.to_be_bytes());
    ihdr.extend_from_slice(&8192u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    push_png_chunk(&mut over_budget_png, b"IHDR", &ihdr);
    push_png_chunk(&mut over_budget_png, b"IEND", &[]);
    assert!(
        png_rgba8_with_options(&over_budget_png, preserve_opts).is_err(),
        "over-budget PNG header must be rejected in preserve mode"
    );

    // Caller limits combine with ColorSpaceConversion::None for both cICP and iCCP profiles.
    let exact_cicp = ImageLimits::new().with_max_side(5).with_max_pixels(5).with_max_alloc(20);
    assert_eq!(
        png_rgba8_with_options(&cicp_p3_png, preserve_opts.with_limits(exact_cicp))
            .expect("exact limits + preserve cICP decode must succeed"),
        untagged_decoded
    );
    assert!(
        png_rgba8_with_options(&cicp_p3_png, preserve_opts.with_limits(exact_cicp.with_max_alloc(19)))
            .is_err()
    );
    let icc_limits = ImageLimits::new()
        .with_max_side(5)
        .with_max_pixels(5)
        .with_max_alloc(display_p3_icc().len() as u64);
    assert_eq!(
        png_rgba8_with_options(&icc_p3_png, preserve_opts.with_limits(icc_limits))
            .expect("limits + preserve iCCP decode must succeed"),
        untagged_decoded
    );
    assert!(
        png_rgba8_with_options(&icc_p3_png, preserve_opts.with_limits(icc_limits.with_max_side(4)))
            .is_err()
    );
}